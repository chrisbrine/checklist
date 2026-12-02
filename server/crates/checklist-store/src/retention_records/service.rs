use super::{
    archive, failure, lock_plan_inputs, lock_work, passes, purge, read_token, revision,
    validate_snapshot,
};
use crate::{
    Error, Store,
    admission::{
        Authorize, Caller, CommandId, CommandOutcome, IssuerKind, OperationRun, Receipt,
        ReceiptBody, RemovalScope, Scope, Terminal, TransactionWork, check_caller,
    },
    base::Lane,
    events::EventDraft,
    identity::{AgentAction, AuthError, IdentityService, Mutation, OwnerCommand, Subject},
    projects::Fault,
    queues::Lease,
};
use checklist_domain::{
    identity::{Audience, Permission, identifier_valid},
    retention_records::Method,
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::sync::Arc;
use uuid::Uuid;

#[derive(Clone)]
pub struct Retention {
    store: Arc<Store>,
    identity: Arc<IdentityService>,
    cursor_key: [u8; 32],
}

#[derive(Debug)]
pub enum RetentionError {
    Auth(AuthError),
    Store(Error),
}

impl From<AuthError> for RetentionError {
    fn from(error: AuthError) -> Self {
        Self::Auth(error)
    }
}

impl From<Error> for RetentionError {
    fn from(error: Error) -> Self {
        Self::Store(error)
    }
}

impl RetentionError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Auth(error) => error.code(),
            Self::Store(error) => error.code(),
        }
    }
}

enum Plan {
    Purge,
    Archive(archive::Plan),
}

struct Prepared {
    snapshot: String,
    plan: Result<Plan, Fault>,
}

impl Retention {
    pub fn new(store: Arc<Store>, identity: Arc<IdentityService>, verifier: &[u8; 32]) -> Self {
        let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, verifier);
        let tag = ring::hmac::sign(&key, b"checklist:retention-receipts:v1");
        let mut cursor_key = [0; 32];
        cursor_key.copy_from_slice(tag.as_ref());
        Self {
            store,
            identity,
            cursor_key,
        }
    }

    pub async fn submit(
        &self,
        access: &str,
        project: &str,
        method: Method,
        args: &Value,
        mutation: Mutation<'_>,
    ) -> Result<Receipt, RetentionError> {
        validate(method, args)?;
        let auth = audience(access, method)?;
        let command_id = mutation.command_id.parse::<CommandId>()?.to_string();
        if auth == Audience::Owner {
            let command = OwnerCommand {
                method: method.name(),
                project: Some(project),
                command_id: mutation.command_id,
                admission: mutation.admission,
                signature: mutation.signature,
                args,
                legacy_digest: None,
                removal_scope: RemovalScope::Project,
                removes_content: method == Method::Purge,
            };
            let owned_project = project.to_owned();
            let owned_args = args.clone();
            return Ok(self
                .identity
                .submit_owner(access, command, move |db, proof| {
                    let project = owned_project.clone();
                    let args = owned_args.clone();
                    let command_id = command_id.clone();
                    Box::pin(async move {
                        Work {
                            ingress: Ingress {
                                project: &project,
                                method,
                                args: &args,
                                command_id: &command_id,
                            },
                            actor: proof.principal().into(),
                            proof: Some(proof.proof_id()),
                        }
                        .admit(db)
                        .await
                    })
                })
                .await?);
        }
        if mutation.signature.is_some() {
            return Err(Error::InvalidInput.into());
        }
        let subject = self.identity.authenticate(access, auth).await?;
        let command_id = &command_id;
        let principal = &subject.principal;
        Ok(self
            .identity
            .submit_agent(
                access,
                project,
                action(method),
                mutation.command_id,
                mutation.admission,
                args,
                async move |db| {
                    Work {
                        ingress: Ingress {
                            project,
                            method,
                            args,
                            command_id,
                        },
                        actor: principal.clone(),
                        proof: None,
                    }
                    .admit(db)
                    .await
                },
            )
            .await?)
    }

    pub async fn read(
        &self,
        access: &str,
        project: &str,
        method: Method,
        args: &Value,
    ) -> Result<Value, RetentionError> {
        validate(method, args)?;
        if !method.read() {
            return Err(Error::InvalidInput.into());
        }
        let auth = audience(access, method)?;
        let subject = self.identity.authenticate(access, auth).await?;
        let read = async |db: &mut PgConnection| {
            if auth == Audience::Agent && method != Method::CleanupReceipts {
                let allowed: bool = sqlx::query_scalar(
                    "SELECT agent_rule_changes='allowed' FROM checklist.projects WHERE id=$1",
                )
                .bind(project)
                .fetch_one(&mut *db)
                .await?;
                if !allowed {
                    return Err(Error::Unauthorized);
                }
            }
            match method {
                Method::CleanupGet => {
                    archive::job(
                        db,
                        project,
                        args["cleanup_job_id"].as_str().ok_or(Error::InvalidInput)?,
                    )
                    .await
                }
                Method::CleanupList => {
                    archive::list(
                        db,
                        project,
                        args["task_id"].as_str().ok_or(Error::InvalidInput)?,
                    )
                    .await
                }
                Method::CleanupReceipts => {
                    let scope = json!({
                        "incarnation":self.store.identity().incarnation,
                        "authority_epoch":subject.epoch,"issuer":subject.id,"principal":subject.principal,
                        "issuer_generation":subject.generation,
                        "grant_generation":grant_generation(db,project,&subject.id).await?,
                    });
                    passes::read(
                        db,
                        passes::Page {
                            args,
                            project,
                            scope,
                            key: &self.cursor_key,
                        },
                    )
                    .await
                }
                _ => Err(Error::InvalidInput),
            }
        };
        if auth == Audience::Agent {
            return Ok(self
                .identity
                .with_agent_authority(access, project, action(method), read)
                .await?);
        }
        let (mut db, current) = self.store.begin(Lane::Snapshot).await?;
        let who = caller(&subject);
        let generation = grant_generation(&mut db, project, &subject.id).await?;
        check_caller(
            &mut db,
            current.authority_epoch,
            who,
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

    /// The operation runner supplies the already-started run and its original
    /// caller/scope. Common admission owns the lease and publication fences.
    pub async fn finish_queued(
        &self,
        method: Method,
        caller: Caller<'_>,
        scope: Scope<'_>,
        run: &OperationRun,
        lease: &Lease,
        policy: &impl Authorize,
    ) -> Result<(), Error> {
        let project = scope.project().ok_or(Error::InvalidInput)?;
        let ReceiptBody::Inline(intent) = &run.intent else {
            return Err(Error::InvalidInput);
        };
        if !method.queued() || intent["method"] != method.name() || intent["project_id"] != project
        {
            return Err(Error::Conflict);
        }
        let args = &intent["args"];
        let command_id = intent["command_id"].as_str().ok_or(Error::InvalidInput)?;
        let proof = intent["owner_proof_id"]
            .as_str()
            .map(str::parse::<Uuid>)
            .transpose()
            .map_err(|_| Error::InvalidInput)?;
        let work = Work {
            ingress: Ingress {
                project,
                method,
                args,
                command_id,
            },
            actor: caller.principal().into(),
            proof,
        };
        for attempt in 0..=1 {
            let prepared = self.prepare(&work, caller).await?;
            let mut invalidated = false;
            let result = self
                .store
                .finish_operation(caller, scope, run, lease, policy, async |db| {
                    let valid = if matches!(&prepared.plan, Ok(Plan::Purge)) {
                        // This purge plan is built under these locks. Unrelated
                        // transactions cannot invalidate an observation it never made.
                        lock_plan_inputs(db, project).await?
                    } else {
                        validate_snapshot(db, project, &prepared.snapshot).await?
                    };
                    if !valid {
                        invalidated = true;
                        if attempt == 0 {
                            return Err(Error::Conflict);
                        }
                        let code = if method.owner_only() {
                            "PURGE_PREVIEW_STALE"
                        } else {
                            "CLEANUP_CONCURRENT_WRITE"
                        };
                        return terminal(Err(failure(code)));
                    }
                    self.commit_prepared(db, &work, prepared.plan).await
                })
                .await;
            if !invalidated || attempt == 1 {
                return result;
            }
        }
        unreachable!("the second preparation always returns")
    }

    async fn prepare(&self, work: &Work<'_>, caller: Caller<'_>) -> Result<Prepared, Error> {
        // A started run is already scoped. The read has no mutations or
        // externally visible result. Current credentials, proof, scope,
        // lease and publication epochs are all checked again at commit.
        let (mut db, _) = self.store.begin(Lane::Snapshot).await?;
        let snapshot = read_token(&mut db).await?;
        let plan = self.observe(&mut db, work, caller).await;
        db.commit().await?;
        Ok(Prepared { snapshot, plan })
    }

    async fn observe(
        &self,
        db: &mut PgConnection,
        work: &Work<'_>,
        caller: Caller<'_>,
    ) -> Result<Plan, Fault> {
        let owner = matches!(
            caller,
            Caller::Issuer {
                kind: IssuerKind::OwnerDevice,
                ..
            }
        );
        if owner != work.proof.is_some() || (work.ingress.method.owner_only() && !owner) {
            return Err(Error::Unauthorized.into());
        }
        work.authorize(db).await?;
        let Ingress {
            project, method, ..
        } = work.ingress;
        if method.owner_only() {
            // Purge planning runs after the corpus and project
            // work fences are held, in the transaction that can remove rows.
            Ok(Plan::Purge)
        } else {
            let lookup = work.ingress.args["task_id"]
                .as_str()
                .ok_or(Error::InvalidInput)?;
            Ok(Plan::Archive(
                archive::plan(db, project, lookup, self.store.identity().incarnation).await?,
            ))
        }
    }

    async fn commit_prepared(
        &self,
        db: &mut PgConnection,
        work: &Work<'_>,
        plan: Result<Plan, Fault>,
    ) -> Result<TransactionWork<Terminal>, Error> {
        let plan = match plan {
            Ok(plan) => plan,
            Err(error) => return terminal(Err(error)),
        };
        if let Err(error) = work.authorize(db).await {
            return terminal(Err(error));
        }
        let Ingress {
            project,
            method,
            args,
            ..
        } = work.ingress;
        match (method, plan) {
            (Method::PurgePreview | Method::Purge, Plan::Purge) => {
                let lookup = args["task_id"].as_str().ok_or(Error::InvalidInput)?;
                let plan = match async {
                    let current = super::ticket(db, project, lookup).await?;
                    revision(args, current.revision)?;
                    purge::plan(
                        db,
                        project,
                        lookup,
                        self.store.identity().incarnation,
                        false,
                        Some((&work.actor, work.ingress.command_id)),
                    )
                    .await
                }
                .await
                {
                    Ok(plan) => plan,
                    Err(error) => return terminal(Err(error)),
                };
                if method == Method::PurgePreview {
                    let result = json!({
                        "preview_id":plan.digest,"digest":plan.digest,"impact":plan.impact,
                        "can_purge":true,"blockers":[],
                        "backup_warning":"Earlier backups and exports may retain this ticket."
                    });
                    return Ok(TransactionWork::new(Terminal::Success(
                        receipt_body(db, result).await?,
                    )));
                }
                if args["preview_digest"].as_str() != Some(&plan.digest) {
                    return terminal(Err(failure("PURGE_PREVIEW_STALE")));
                }
                match purge::apply(db, project, &plan, &work.actor, work.proof).await {
                    Ok((result, event, wake)) => {
                        let mut transaction = terminal(Ok(result))?;
                        transaction.events.push(event);
                        transaction.wake_jobs = wake;
                        Ok(transaction)
                    }
                    Err(error) => terminal(Err(error)),
                }
            }
            (Method::ArchivePreview, Plan::Archive(plan)) => {
                match archive::preview(db, project, &plan).await {
                    Ok(result) => Ok(TransactionWork::new(Terminal::Success(
                        receipt_body(db, result).await?,
                    ))),
                    Err(error) => terminal(Err(error)),
                }
            }
            (Method::ArchiveWithCleanup, Plan::Archive(plan)) => {
                if let Err(error) = revision(args, plan.ticket.revision) {
                    return terminal(Err(error));
                }
                match archive::apply(db, project, args, &plan).await {
                    Ok((data, wake)) => {
                        let mut audit = json!({});
                        if let Some(reason) = data["reason"].as_str() {
                            audit["reason"] = json!(reason)
                        }
                        let mut transaction = terminal(Ok(data))?;
                        transaction.events.push(work.event(
                            &plan.ticket.id,
                            "task",
                            "task_archive",
                            plan.ticket.revision + 1,
                            audit,
                        ));
                        transaction.wake_jobs = wake;
                        Ok(transaction)
                    }
                    Err(error) => terminal(Err(error)),
                }
            }
            _ => Err(Error::Conflict),
        }
    }
}

#[derive(Clone, Copy)]
struct Ingress<'a> {
    project: &'a str,
    method: Method,
    args: &'a Value,
    command_id: &'a str,
}

struct Work<'a> {
    ingress: Ingress<'a>,
    actor: String,
    proof: Option<Uuid>,
}

impl Work<'_> {
    async fn authorize(&self, db: &mut PgConnection) -> Result<(), Fault> {
        let Ingress {
            project,
            method,
            command_id,
            ..
        } = self.ingress;
        let state: (bool, bool) = sqlx::query_as(
            "SELECT archived,agent_rule_changes='allowed' FROM checklist.projects WHERE id=$1",
        )
        .bind(project)
        .fetch_optional(&mut *db)
        .await?
        .ok_or(Error::NotFound)?;
        if state.0 && !matches!(method, Method::CleanupCancel | Method::PurgePreview) {
            return Err(failure("PROJECT_ARCHIVED"));
        }
        if let Some(proof) = self.proof {
            let verified: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM checklist.owner_proofs
                 WHERE challenge_id=$1 AND principal=$2 AND project_id=$3 AND action=$4 AND command_id=$5)",
            ).bind(proof).bind(&self.actor).bind(project).bind(method.name())
                .bind(command_id.parse::<Uuid>().map_err(|_| Error::InvalidInput)?)
                .fetch_one(db).await?;
            if !verified {
                return Err(Error::Unauthorized.into());
            }
        } else if method.owner_only() {
            return Err(failure("FORBIDDEN"));
        } else if !state.1 {
            return Err(failure("HUMAN_CHANNEL_REQUIRED"));
        }
        Ok(())
    }

    async fn admit(self, db: &mut PgConnection) -> Result<TransactionWork<CommandOutcome>, Error> {
        let Ingress {
            project,
            method,
            args,
            command_id,
        } = self.ingress;
        if !method.queued() {
            lock_work(db, project).await?;
        }
        let transaction = if let Err(error) = self.authorize(db).await {
            terminal(Err(error))?
        } else if method.queued() {
            return Ok(TransactionWork::new(CommandOutcome::Queue {
                intent: ReceiptBody::Inline(json!({
                    "method":method.name(),"project_id":project,"args":args,
                    "command_id":command_id,"owner_proof_id":self.proof
                })),
            }));
        } else {
            let result = match method {
                Method::ArchiveSettings => archive::save_settings(db, project, args).await,
                Method::CleanupCancel | Method::CleanupRetry => {
                    archive::change_job(db, project, args, method == Method::CleanupRetry).await
                }
                _ => Err(Error::InvalidInput.into()),
            };
            match result {
                Ok(data) => {
                    let id = data["id"].as_str().ok_or(Error::Conflict)?;
                    let revision = data["revision"].as_i64().ok_or(Error::Conflict)?;
                    let (kind, family) = match method {
                        Method::ArchiveSettings => ("archive_storage_settings_changed", "project"),
                        Method::CleanupCancel => ("archive_cleanup_canceled", "cleanup_job"),
                        _ => ("archive_cleanup_retry_queued", "cleanup_job"),
                    };
                    let mut tx = terminal(Ok(data.clone()))?;
                    tx.wake_jobs = method == Method::CleanupRetry;
                    tx.events
                        .push(self.event(id, family, kind, revision, json!({})));
                    tx
                }
                Err(error) => terminal(Err(error))?,
            }
        };
        Ok(TransactionWork {
            outcome: CommandOutcome::Complete(transaction.outcome),
            events: transaction.events,
            wake_jobs: transaction.wake_jobs,
            protected_refcount: transaction.protected_refcount,
        })
    }

    fn event(
        &self,
        id: &str,
        family: &str,
        kind: &str,
        revision: i64,
        payload: Value,
    ) -> EventDraft {
        EventDraft {
            id: Uuid::new_v4(),
            project_id: Some(self.ingress.project.into()),
            entity_id: Some(id.into()),
            actor: self.actor.clone(),
            kind: kind.into(),
            entity_kind: Some(family.into()),
            entity_revision: Some(revision),
            visibility: "project".into(),
            visibility_key: None,
            owner_proof_id: self.proof,
            payload,
        }
    }
}

fn terminal(result: Result<Value, Fault>) -> Result<TransactionWork<Terminal>, Error> {
    Ok(TransactionWork::new(match result {
        Ok(data) => Terminal::Success(ReceiptBody::Inline(data)),
        Err(Fault::Rule(code, details)) => Terminal::Failure {
            code: code.into(),
            body: Some(ReceiptBody::Inline(details)),
        },
        Err(Fault::Store(error)) => return Err(error),
    }))
}

fn audience(access: &str, method: Method) -> Result<Audience, RetentionError> {
    if access.starts_with("owner.access.") {
        Ok(Audience::Owner)
    } else if access.starts_with("agent.access.") && !method.owner_only() {
        Ok(Audience::Agent)
    } else if access.starts_with("agent.access.") {
        Err(Error::Unauthorized.into())
    } else {
        Err(AuthError::Unauthenticated.into())
    }
}

fn action(method: Method) -> AgentAction {
    AgentAction {
        method: method.name(),
        capability: method.name(),
        role: "worker",
        permission: if method.read() {
            Permission::Read
        } else {
            Permission::Write
        },
    }
}

fn caller(subject: &Subject) -> Caller<'_> {
    Caller::Issuer {
        principal: &subject.principal,
        id: &subject.id,
        kind: IssuerKind::OwnerDevice,
        generation: subject.generation,
        authority_epoch: subject.epoch,
    }
}

async fn grant_generation(
    db: &mut PgConnection,
    project: &str,
    issuer: &str,
) -> Result<i64, Error> {
    sqlx::query_scalar(
        "SELECT generation::bigint FROM checklist.project_grants
         WHERE project_id=$1 AND issuer_id=$2 AND revoked_at IS NULL",
    )
    .bind(project)
    .bind(issuer)
    .fetch_optional(db)
    .await?
    .ok_or(Error::Unauthorized)
}

fn validate(method: Method, args: &Value) -> Result<(), Error> {
    let valid_id = |key: &str| args[key].as_str().is_some_and(identifier_valid);
    let fields = match method {
        Method::PurgePreview => &["task_id", "expected_revision"][..],
        Method::Purge => &["task_id", "expected_revision", "preview_digest"],
        Method::ArchivePreview | Method::CleanupList => &["task_id"],
        Method::ArchiveWithCleanup => &[
            "task_id",
            "action",
            "cleanup",
            "cleanup_preview_id",
            "reason",
            "expected_revision",
        ],
        Method::ArchiveSettings => &["archive_storage", "settings_revision", "expected_revision"],
        Method::CleanupGet => &["cleanup_job_id"],
        Method::CleanupReceipts => &["receipt_id", "section", "cursor", "limit"],
        Method::CleanupCancel | Method::CleanupRetry => &["cleanup_job_id", "expected_revision"],
    };
    if args
        .as_object()
        .is_none_or(|args| args.keys().any(|key| !fields.contains(&key.as_str())))
    {
        return Err(Error::InvalidInput);
    }
    let valid = match method {
        Method::ArchiveSettings => args["archive_storage"].is_object(),
        Method::CleanupCancel | Method::CleanupRetry | Method::CleanupGet => {
            valid_id("cleanup_job_id")
        }
        Method::CleanupReceipts => {
            args.get("receipt_id")
                .is_none_or(|_| valid_id("receipt_id"))
                && args.get("section").is_none_or(|section| {
                    args.get("receipt_id").is_some()
                        && matches!(
                            section.as_str(),
                            Some("items" | "objects" | "source_build_cache")
                        )
                })
                && args
                    .get("cursor")
                    .is_none_or(|cursor| cursor.as_str().is_some_and(|cursor| cursor.len() <= 512))
                && args
                    .get("limit")
                    .is_none_or(|limit| limit.as_i64().is_some_and(|n| (1..=50).contains(&n)))
        }
        Method::Purge => {
            valid_id("task_id")
                && args["preview_digest"].as_str().is_some_and(|v| {
                    v.len() == 64
                        && v.bytes()
                            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                })
        }
        Method::ArchiveWithCleanup => {
            valid_id("task_id")
                && args["cleanup"] == true
                && args.get("action").is_none_or(|value| value == "archive")
                && args
                    .get("cleanup_preview_id")
                    .is_none_or(|_| valid_id("cleanup_preview_id"))
                && args
                    .get("reason")
                    .is_none_or(|value| value.as_str().is_some_and(|text| text.len() <= 4000))
        }
        _ => valid_id("task_id"),
    };
    if valid {
        Ok(())
    } else {
        Err(Error::InvalidInput)
    }
}

async fn receipt_body(db: &mut PgConnection, data: Value) -> Result<ReceiptBody, Error> {
    let bytes = serde_json::to_vec(&data).map_err(|_| Error::InvalidInput)?;
    const PART: usize = 256 * 1024;
    if bytes.len() < PART / 2 {
        return Ok(ReceiptBody::Inline(data));
    }
    if bytes.len() > PART * 64 {
        return Err(Error::InvalidInput);
    }
    let id = Uuid::new_v4();
    let parts: Vec<&[u8]> = bytes.chunks(PART).collect();
    sqlx::query(
        "INSERT INTO checklist.payloads(id,bytes,sha256,part_count) VALUES($1,$2,sha256($3),$4)",
    )
    .bind(id)
    .bind(bytes.len() as i64)
    .bind(&bytes)
    .bind(parts.len() as i32)
    .execute(&mut *db)
    .await?;
    sqlx::query(
        "INSERT INTO checklist.payload_parts(payload_id,ordinal,data)
         SELECT $1,ordinal-1,part FROM unnest($2::bytea[]) WITH ORDINALITY AS parts(part,ordinal)",
    )
    .bind(id)
    .bind(parts)
    .execute(db)
    .await?;
    Ok(ReceiptBody::Payload(id))
}
