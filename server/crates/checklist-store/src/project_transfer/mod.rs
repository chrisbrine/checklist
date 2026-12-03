//! Scoped transfer operations. Stage readers resolve authenticated opaque
//! uploads. Only this component's ordinary-project mapper can create live rows.

mod export;
mod history;
mod materialize;
mod staging;
mod state;

pub use history::retire_for_purged_ticket;
pub use staging::ObjectStageReader;

use crate::{
    Error, Store,
    admission::{
        Authorize, Caller, CommandOutcome, IssuerKind, OperationRun, Receipt, ReceiptBody,
        RemovalScope, Scope, Terminal, TransactionWork, check_caller,
    },
    base::Lane,
    events::EventDraft,
    identity::{AgentAction, AuthError, IdentityService, Mutation, OwnerCommand},
    media_authoring::records::body_for_storage,
    projects::Fault,
    queues::Lease,
};
use checklist_domain::{
    identity::{Audience, Digest, Permission, identifier_valid},
    project_transfer::{Bundle, HISTORICAL, Method, Stage, is_digest, string},
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::{future::Future, sync::Arc, time::Duration};
use uuid::Uuid;

#[derive(Clone)]
pub struct ProjectTransfer {
    store: Arc<Store>,
    identity: Arc<IdentityService>,
}

/// A deployment reader must check the exact originating issuer, project and
/// grant generation from the operation, and return only finalized verified
/// staging content. It is never given a path or client-supplied file digest.
pub trait StageReader: Sync {
    fn load(
        &self,
        caller: Caller<'_>,
        scope: Scope<'_>,
        upload: &str,
    ) -> impl Future<Output = Result<Stage, Error>> + Send;
}

impl ProjectTransfer {
    pub fn new(store: Arc<Store>, identity: Arc<IdentityService>) -> Self {
        Self { store, identity }
    }

    pub async fn submit<'a>(
        &'a self,
        access: &'a str,
        project: &'a str,
        method: Method,
        args: &'a Value,
        mutation: Mutation<'a>,
    ) -> Result<Receipt, AuthError> {
        validate(method, project, args)?;
        if method == Method::Receipt {
            return Err(Error::InvalidInput.into());
        }
        match audience(access)? {
            Audience::Owner => {
                let command = OwnerCommand {
                    method: method.name(),
                    project: Some(project),
                    command_id: mutation.command_id,
                    admission: mutation.admission,
                    signature: mutation.signature,
                    args,
                    legacy_digest: None,
                    removal_scope: RemovalScope::Project,
                    removes_content: false,
                };
                let project = project.to_owned();
                let args = args.clone();
                self.identity
                    .submit_owner(access, command, move |db, proof| {
                        let project = project.clone();
                        let args = args.clone();
                        Box::pin(async move {
                            admit(db, &project, method, &args, Some(proof.proof_id())).await
                        })
                    })
                    .await
            }
            Audience::Agent if method != Method::Export && mutation.signature.is_none() => Ok(self
                .identity
                .submit_agent_boxed(
                    access,
                    crate::identity::AgentCommand {project,action:action(method),mutation,args},
                    (project.to_owned(), method, args.clone()),
                    |db, (project, method, args)| Box::pin(admit(db, project, *method, args, None)),
                )
                .await?),
            _ => Err(Error::Unauthorized.into()),
        }
    }

    pub async fn receipt(
        &self,
        access: &str,
        project: &str,
        args: &Value,
    ) -> Result<Value, AuthError> {
        validate(Method::Receipt, project, args)?;
        let id = args["receipt_id"].as_str().ok_or(Error::InvalidInput)?;
        let read = async |db: &mut PgConnection| history::receipt(db, project, id).await;
        if audience(access)? == Audience::Agent {
            return Ok(self
                .identity
                .with_agent_authority(access, project, action(Method::Receipt), async |db| {
                    let row = state::project(db, project).await?;
                    if row["agent_rule_changes"] != "allowed" {
                        return Err(Error::Unauthorized);
                    }
                    read(db).await
                })
                .await?);
        }
        let subject = self.identity.authenticate(access, Audience::Owner).await?;
        let (mut db, current) = self.store.begin(Lane::Snapshot).await?;
        let generation: i64 = sqlx::query_scalar(
            "SELECT generation::bigint FROM checklist.project_grants
             WHERE project_id=$1 AND issuer_id=$2 AND revoked_at IS NULL",
        )
        .bind(project)
        .bind(&subject.id)
        .fetch_optional(&mut *db)
        .await
        .map_err(Error::from)?
        .ok_or(Error::Unauthorized)?;
        check_caller(
            &mut db,
            current.authority_epoch,
            Caller::Issuer {
                principal: &subject.principal,
                id: &subject.id,
                kind: IssuerKind::OwnerDevice,
                generation: subject.generation,
                authority_epoch: subject.epoch,
            },
            Scope::Project {
                id: project,
                grant_generation: generation,
            },
        )
        .await?;
        let result = read(&mut db).await?;
        db.commit().await.map_err(Error::from)?;
        Ok(result)
    }

    /// Shared admission owns the recorded issuer, operation/lease identity and
    /// removal epoch. It rechecks those fences before publishing any result.
    #[allow(
        clippy::too_many_arguments,
        reason = "The shared worker supplies the original run, lease, caller and scope separately."
    )]
    pub async fn finish(
        &self,
        method: Method,
        caller: Caller<'_>,
        scope: Scope<'_>,
        run: &OperationRun,
        lease: &Lease,
        policy: &impl Authorize,
        stages: &impl StageReader,
    ) -> Result<(), Error> {
        let project = scope.project().ok_or(Error::InvalidInput)?;
        let ReceiptBody::Inline(intent) = &run.intent else {
            return Err(Error::Conflict);
        };
        let command = &intent["args"];
        if method == Method::Receipt
            || intent["method"] != method.name()
            || intent["project_id"] != project
        {
            return Err(Error::Conflict);
        }
        validate(method, project, command)?;
        let proof: Option<Uuid> = serde_json::from_value(intent["owner_proof_id"].clone())
            .map_err(|_| Error::Conflict)?;
        if owner(caller) != proof.is_some() || method == Method::Export && proof.is_none() {
            return Err(Error::Unauthorized);
        }
        let work = Work {
            project,
            command,
            actor: caller.principal(),
            proof,
        };
        let source = if matches!(method, Method::Preview | Method::Commit) {
            let upload = command["staged_upload"]
                .as_str()
                .ok_or(Error::InvalidInput)?;
            let schema = command["source_format"]
                .as_str()
                .ok_or(Error::InvalidInput)?;
            tokio::time::timeout(Duration::from_secs(30), stages.load(caller, scope, upload))
                .await
                .map_err(|_| "IMPORT_SOURCE_TIMED_OUT")
                .and_then(|loaded| {
                    loaded.map_err(|error| match error {
                        Error::Conflict => "IMPORT_PREVIEW_CHANGED",
                        Error::InvalidInput => "IMPORT_SHAPE_INVALID",
                        _ => "IMPORT_SOURCE_UNAVAILABLE",
                    })
                })
                .and_then(|stage| Bundle::read(stage, schema))
                .map(Some)
        } else {
            Ok(None)
        };
        let snapshot = match (method, &source) {
            (Method::Preview, Ok(Some(bundle))) => Some(self.prepare(&work, Some(bundle)).await?),
            (Method::Export, _) => Some(self.prepare(&work, None).await?),
            _ => None,
        };
        self.store
            .finish_operation(caller, scope, run, lease, policy, async |db| {
                let row = state::project(db, project).await?;
                if let Err(fault) = work.check(&row) {
                    return terminal(db, Err(fault), Vec::new()).await;
                }
                let source = match source {
                    Ok(source) => source,
                    Err(code) => return terminal(db, Err(Fault::code(code)), Vec::new()).await,
                };
                if let Some(snapshot) = snapshot {
                    return terminal(db, snapshot, Vec::new()).await;
                }
                state::lock(db, project).await?;
                let row = state::project(db, project).await?;
                let mut events = Vec::new();
                let value = match work.check(&row) {
                    Ok(()) if method == Method::Commit => {
                        work.commit(
                            db,
                            &row,
                            source.as_ref().ok_or(Error::Conflict)?,
                            &mut events,
                        )
                        .await
                    }
                    Ok(()) if method == Method::Rollback => work.rollback(db, &mut events).await,
                    Ok(()) => Err(Error::Conflict.into()),
                    Err(fault) => Err(fault),
                };
                terminal(db, value, events).await
            })
            .await
    }

    async fn prepare(
        &self,
        work: &Work<'_>,
        bundle: Option<&Bundle>,
    ) -> Result<Result<Value, Fault>, Error> {
        let (mut db, _) = self.store.begin(Lane::Snapshot).await?;
        let row = state::project(&mut db, work.project).await?;
        let value = match work.check(&row) {
            Ok(()) => match bundle {
                Some(bundle) => work.preview(&mut db, &row, bundle).await,
                None => export::capture(&mut db, work.project, &row).await,
            },
            Err(fault) => Err(fault),
        };
        db.commit().await?;
        Ok(value)
    }
}

struct Work<'a> {
    project: &'a str,
    command: &'a Value,
    actor: &'a str,
    proof: Option<Uuid>,
}

impl Work<'_> {
    fn check(&self, row: &Value) -> Result<(), Fault> {
        if self.proof.is_none() && row["agent_rule_changes"] != "allowed" {
            return Err(Fault::code("HUMAN_CHANNEL_REQUIRED"));
        }
        if row["archived"] == true {
            return Err(Fault::code("PROJECT_ARCHIVED"));
        }
        Ok(())
    }

    fn namespace(&self) -> &str {
        self.command["source_namespace"]
            .as_str()
            .expect("validated namespace")
    }

    fn epic(&self) -> Option<&str> {
        self.command["epic_id"].as_str()
    }

    fn digest(&self, bundle: &Bundle, destination: &str) -> Result<String, Error> {
        Ok(Digest::canonical(&(
            &bundle.schema,
            self.namespace(),
            &bundle.source_hash,
            destination,
            self.epic(),
        ))
        .map_err(Error::from)?
        .to_string())
    }

    async fn preview(
        &self,
        db: &mut PgConnection,
        row: &Value,
        bundle: &Bundle,
    ) -> Result<Value, Fault> {
        let blockers = materialize::blockers(db, self.project, bundle, self.epic()).await?;
        let destination = state::digest(db, self.project, None).await?;
        let digest = self.digest(bundle, &destination)?;
        let revision = row["revision"].as_i64().ok_or(Error::Conflict)?;
        Ok(bundle.preview(self.namespace(), revision, &digest, &blockers))
    }

    async fn commit(
        &self,
        db: &mut PgConnection,
        row: &Value,
        bundle: &Bundle,
        events: &mut Vec<EventDraft>,
    ) -> Result<Value, Fault> {
        if let Some((id,state,hash)) = sqlx::query_as::<_, (String,Option<String>,Option<String>)>(
            "SELECT id::text,state,details->>'source_sha256'
             FROM checklist.workflow_records WHERE project_id=$1 AND family='import_receipt'
               AND details ? 'source_namespace' AND (details->>'source_namespace') COLLATE \"C\"=$2",
        ).bind(self.project).bind(self.namespace()).fetch_optional(&mut *db).await? {
            if state.as_deref() != Some("committed") || hash.as_deref() != Some(&bundle.source_hash) {
                return Err(Fault::code("IMPORT_SOURCE_CONFLICT"));
            }
            return Ok(json!({"receipt_id":id,"source_replayed":true}));
        }
        self.revision(row["revision"].as_i64())?;
        let destination = state::digest(db, self.project, None).await?;
        if self.command["preview_digest"] != self.digest(bundle, &destination)? {
            return Err(Fault::code("IMPORT_PREVIEW_CHANGED"));
        }
        let blockers = materialize::blockers(db, self.project, bundle, self.epic()).await?;
        if !blockers.is_empty() {
            let code = if blockers.iter().all(|reason| {
                reason.starts_with("epic_required:") || reason == "destination_epic_unavailable"
            }) {
                "EPIC_REQUIRED"
            } else {
                "IMPORT_MAPPING_REQUIRED"
            };
            // The commit refusal is written after the semantic savepoint rolls
            // back. Its inline summary points to the full list in Preview.
            return Err(Fault::Rule(
                code,
                json!({
                    "blocker_count":blockers.len(),
                    "blockers":blockers.iter().filter(|reason| reason.len() <= 1_000).take(10).collect::<Vec<_>>(),
                    "preview_digest":self.command["preview_digest"]
                }),
            ));
        }
        let receipt = Uuid::new_v4().to_string();
        let created = materialize::Mapper::new(self.project, self.namespace(), &receipt, bundle)
            .apply(db, bundle, row, self.epic(), self.actor)
            .await?;
        let audit = self.event(&receipt,"project_imported",1,
            json!({"source_namespace":self.namespace(),"source_sha256":bundle.source_hash,"authority":HISTORICAL}));
        let meta = json!({
            "source_namespace":self.namespace(), "source_sha256":bundle.source_hash,"source_schema":bundle.schema,
            "previous_project":{"next_ticket_number":row["next_ticket_number"],
                "next_epic_number":row["next_epic_number"],"next_triage_number":row["next_triage_number"]},
            "import_event":audit.id.to_string(),
            "origin":if self.proof.is_some() {"human_ui"} else {"agent"},
            "created_by":self.actor,"authority":HISTORICAL
        });
        // Rollback material is private and may exceed a single JSONB row.
        let payload = history::write_value(
            db,
            &json!({
                "created":created,"previous_project":meta["previous_project"],
                "files":bundle.files.iter().map(|file|file.review()).collect::<Vec<_>>(),
                "diagnostics":bundle.diagnostics,
            }),
        )
        .await?;
        let mut meta = meta;
        meta.as_object_mut()
            .ok_or(Error::Conflict)?
            .remove("previous_project");
        sqlx::query(
            "INSERT INTO checklist.workflow_records(id,project_id,revision,family,state,actor,created_at,details,payload_id)
             VALUES($1,$2,1,'import_receipt','committed',$3,statement_timestamp(),$4,$5)",
        ).bind(&receipt).bind(self.project).bind(self.actor).bind(meta).bind(payload).execute(&mut *db).await?;
        history::archive(db, self.project, &receipt, self.namespace(), bundle).await?;
        let post = state::digest(db, self.project, None).await?;
        sqlx::query("UPDATE checklist.workflow_records SET details=details||jsonb_build_object('post_digest',$3::text)
                     WHERE project_id=$1 AND id=$2 AND family='import_receipt'")
            .bind(self.project).bind(&receipt).bind(post).execute(db).await?;
        events.push(audit);
        let count = |table| created[table].as_array().map_or(0, Vec::len);
        let live_count: usize = created
            .as_object()
            .ok_or(Error::Conflict)?
            .values()
            .filter_map(Value::as_array)
            .map(Vec::len)
            .sum();
        Ok(
            json!({"receipt_id":receipt,"task_count":count("tickets"),"source_sha256":bundle.source_hash,
            "created_records":live_count+bundle.entries.len()+1,"authority":HISTORICAL}),
        )
    }

    async fn rollback(
        &self,
        db: &mut PgConnection,
        events: &mut Vec<EventDraft>,
    ) -> Result<Value, Fault> {
        let receipt = self.command["receipt_id"]
            .as_str()
            .ok_or(Error::InvalidInput)?;
        let (revision, status, meta, payload): (i64, Option<String>, Value, Option<Uuid>) =
            sqlx::query_as(
                "SELECT revision::bigint,state,details,payload_id FROM checklist.workflow_records
             WHERE project_id=$1 AND id=$2 AND family='import_receipt'",
            )
            .bind(self.project)
            .bind(receipt)
            .fetch_optional(&mut *db)
            .await?
            .ok_or(Error::NotFound)?;
        self.revision(Some(revision))?;
        let import_event = meta["import_event"]
            .as_str()
            .ok_or_else(|| Fault::code("IMPORT_ROLLBACK_CHANGED"))?;
        if status.as_deref() != Some("committed")
            || meta["post_digest"] != state::digest(db, self.project, Some(import_event)).await?
        {
            return Err(Fault::code("IMPORT_ROLLBACK_CHANGED"));
        }
        let audit_exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM checklist.events WHERE project_id=$1 AND id=$2 AND entity_id=$3 AND kind='project_imported')",
        ).bind(self.project).bind(import_event).bind(receipt).fetch_one(&mut *db).await?;
        if !audit_exists {
            return Err(Fault::code("IMPORT_ROLLBACK_CHANGED"));
        }
        let private =
            crate::projects::read_receipt_payload(db, payload.ok_or(Error::Conflict)?).await?;
        history::remove(db, self.project, receipt).await?;
        materialize::remove(db, self.project, &private["created"]).await?;
        let previous = &private["previous_project"];
        sqlx::query(
            "UPDATE checklist.projects SET revision=revision+1,
               next_ticket_number=($2->>'next_ticket_number')::bigint,next_epic_number=($2->>'next_epic_number')::bigint,
               next_triage_number=($2->>'next_triage_number')::bigint,updated_at=statement_timestamp()
             WHERE id=$1",
        ).bind(self.project).bind(previous).execute(&mut *db).await?;
        sqlx::query(
            "UPDATE checklist.workflow_records SET revision=revision+1,state='rolled_back',
               details=details||jsonb_build_object('rolled_back_by',$3::text)
             WHERE project_id=$1 AND id=$2 AND family='import_receipt'",
        )
        .bind(self.project)
        .bind(receipt)
        .bind(self.actor)
        .execute(db)
        .await?;
        let revision = revision.checked_add(1).ok_or(Error::Conflict)?;
        events.push(self.event(
            receipt,
            "project_import_rolled_back",
            revision,
            json!({"preserved_managed_bytes":true}),
        ));
        Ok(
            json!({"receipt_id":receipt,"state":"rolled_back","revision":revision,"preserved_managed_bytes":true}),
        )
    }

    fn revision(&self, actual: Option<i64>) -> Result<(), Fault> {
        if self.command["expected_revision"].as_i64() != actual {
            return Err(Fault::code("REVISION_CONFLICT"));
        }
        Ok(())
    }

    fn event(&self, receipt: &str, kind: &str, revision: i64, payload: Value) -> EventDraft {
        EventDraft {
            id: Uuid::new_v4(),
            project_id: Some(self.project.into()),
            entity_id: Some(receipt.into()),
            actor: self.actor.into(),
            kind: kind.into(),
            entity_kind: Some("import_receipt".into()),
            entity_revision: Some(revision),
            visibility: "project".into(),
            visibility_key: None,
            owner_proof_id: self.proof,
            payload,
        }
    }
}

async fn admit(
    db: &mut PgConnection,
    project: &str,
    method: Method,
    args: &Value,
    proof: Option<Uuid>,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    let row = state::project(db, project).await?;
    if proof.is_none() && row["agent_rule_changes"] != "allowed" {
        return Err(Error::Unauthorized);
    }
    Ok(TransactionWork::new(CommandOutcome::Queue {
        intent: ReceiptBody::Inline(json!({
            "method":method.name(),"project_id":project,"owner_proof_id":proof,"args":args
        })),
    }))
}

async fn terminal(
    db: &mut PgConnection,
    result: Result<Value, Fault>,
    events: Vec<EventDraft>,
) -> Result<TransactionWork<Terminal>, Error> {
    let outcome = match result {
        Ok(value) => {
            if serde_json::to_vec(&value)
                .map_err(|_| Error::InvalidInput)?
                .len()
                > checklist_domain::project_transfer::MAX_DOCUMENT
            {
                Terminal::Failure {
                    code: "RESULT_TOO_LARGE".into(),
                    body: None,
                }
            } else {
                Terminal::Success(body_for_storage(db, &value).await?)
            }
        }
        Err(Fault::Rule(code, details)) => Terminal::Failure {
            code: code.into(),
            body: Some(ReceiptBody::Inline(details)),
        },
        Err(Fault::Store(error)) => return Err(error),
    };
    Ok(TransactionWork {
        outcome,
        events,
        wake_jobs: false,
        protected_refcount: 0,
    })
}

pub fn action(method: Method) -> AgentAction {
    AgentAction {
        method: method.name(),
        capability: method.name(),
        role: "worker",
        permission: if method == Method::Receipt {
            Permission::Read
        } else {
            Permission::Write
        },
    }
}

fn audience(access: &str) -> Result<Audience, AuthError> {
    if access.starts_with("owner.access.") {
        Ok(Audience::Owner)
    } else if access.starts_with("agent.access.") {
        Ok(Audience::Agent)
    } else {
        Err(AuthError::Unauthenticated)
    }
}

fn owner(caller: Caller<'_>) -> bool {
    matches!(
        caller,
        Caller::Issuer {
            kind: IssuerKind::OwnerDevice,
            ..
        }
    )
}

fn validate(method: Method, project: &str, args: &Value) -> Result<(), Error> {
    let fields = match method {
        Method::Preview => &[
            "staged_upload",
            "source_format",
            "source_namespace",
            "epic_id",
        ][..],
        Method::Commit => &[
            "staged_upload",
            "source_format",
            "source_namespace",
            "epic_id",
            "expected_revision",
            "preview_digest",
        ],
        Method::Rollback => &["receipt_id", "expected_revision"],
        Method::Receipt => &["receipt_id"],
        Method::Export => &[],
    };
    let invalid = !identifier_valid(project)
        || args
            .as_object()
            .is_none_or(|object| object.keys().any(|field| !fields.contains(&field.as_str())));
    if invalid {
        return Err(Error::InvalidInput);
    }
    if matches!(method, Method::Preview | Method::Commit)
        && (string(&args["source_format"], 100).is_none()
            || string(&args["source_namespace"], 500).is_none()
            || !args["staged_upload"].as_str().is_some_and(opaque)
            || args
                .get("epic_id")
                .is_some_and(|v| !v.as_str().is_some_and(identifier_valid)))
    {
        return Err(Error::InvalidInput);
    }
    if matches!(method, Method::Commit | Method::Rollback)
        && args["expected_revision"]
            .as_i64()
            .is_none_or(|revision| revision <= 0)
    {
        return Err(Error::InvalidInput);
    }
    if matches!(method, Method::Receipt | Method::Rollback)
        && !args["receipt_id"].as_str().is_some_and(identifier_valid)
    {
        return Err(Error::InvalidInput);
    }
    if method == Method::Commit && !args["preview_digest"].as_str().is_some_and(is_digest) {
        return Err(Error::InvalidInput);
    }
    Ok(())
}

fn opaque(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 1_024
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        && !matches!(value, "." | "..")
}
