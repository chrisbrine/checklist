use super::objects::{MediaObjects, OriginalRead};
use super::{
    Admission, Fault, INTAKE, Method, author, files, get, media, page, plans, publish, rule,
    write_round,
};
use super::{mapping::Input, wire::validate};
use crate::{
    Error, Store,
    admission::{
        Caller, CommandId, CommandOutcome, IssuerKind, Receipt, ReceiptBody, ReceiptOutcome,
        RemovalScope, Scope, Terminal, TransactionWork, check_caller,
    },
    base::Lane,
    identity::{AgentAction, AuthError, IdentityService, Mutation, OwnerCommand, Subject},
    projects::{Actor, ResourceView, resource_etag},
};
use checklist_domain::identity::{Audience, Permission};
use ring::hmac;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::sync::Arc;
use uuid::Uuid;

#[derive(Clone)]
pub struct MediaIntake {
    identity: Arc<IdentityService>,
    store: Arc<Store>,
    authoring_key: hmac::Key,
    cursor_key: ring::aead::LessSafeKey,
    key_version: i32,
    objects: Option<Arc<MediaObjects>>,
    #[cfg(feature = "media-intake-test-support")]
    test_verifier: Option<Arc<dyn files::FileVerifier>>,
}

/// In-memory preparation bound to one exact command, caller and grant.
pub struct PreparedSelection {
    command: String,
    binding: Value,
    intent: crate::admission::CommandDigest,
    rows: files::SelectionRows,
}

pub struct OperationInput<'a> {
    pub method: Method,
    pub scope: Scope<'a>,
    pub caller: Caller<'a>,
    pub args: &'a Value,
    pub command_id: &'a str,
    pub proof: Option<Uuid>,
    pub selection: Option<&'a PreparedSelection>,
}

impl MediaIntake {
    /// Both media fragments use the primary's identity verifier and key version.
    /// Without a configured 4A service, only literal intake is available.
    pub fn new(
        identity: Arc<IdentityService>,
        store: Arc<Store>,
        verifier: &[u8; 32],
        key_version: i32,
        objects: Option<Arc<MediaObjects>>,
    ) -> Self {
        let key = hmac::Key::new(hmac::HMAC_SHA256, verifier);
        let authoring_key = hmac::sign(&key, b"checklist:media-authoring:v1");
        let cursor_key = hmac::sign(&key, b"checklist:media-intake-cursor:v1");
        Self {
            identity,
            store,
            authoring_key: hmac::Key::new(hmac::HMAC_SHA256, authoring_key.as_ref()),
            cursor_key: ring::aead::LessSafeKey::new(
                ring::aead::UnboundKey::new(&ring::aead::AES_256_GCM, cursor_key.as_ref())
                    .expect("SHA-256 key"),
            ),
            key_version,
            objects,
            #[cfg(feature = "media-intake-test-support")]
            test_verifier: None,
        }
    }

    #[cfg(feature = "media-intake-test-support")]
    pub fn with_test_file_verifier(mut self, verifier: Arc<dyn files::FileVerifier>) -> Self {
        self.test_verifier = Some(verifier);
        self
    }

    pub async fn original_read(&self, access: &str, input: &OriginalRead) -> Result<Value, Fault> {
        let seconds = input.seconds()?;
        let subject = self.identity.authenticate(access, Audience::Owner).await?;
        let (mut db, _) = self.store.begin(Lane::Write).await?;
        let project = &input.project_id;
        let caller = caller(&subject);
        let grant = scope(&mut db, caller, project).await?;
        // Recheck the access credential while the live issuer and grant are locked.
        self.identity.authenticate(access, Audience::Owner).await?;
        let auth = self.binding(caller, grant, None)?;
        let objects = self
            .objects
            .as_ref()
            .ok_or_else(|| rule("OBJECT_STORE_UNAVAILABLE"))?;
        crate::projects::lock_project_work(&mut db, project).await?;
        let round = get(&mut db, project, media::ROUND, &json!(input.round_id)).await?;
        super::require_visible(&mut db, &round).await?;
        let item = super::child(
            &mut db,
            &round,
            media::ITEM,
            &json!(input.item_id),
            "round_id",
        )
        .await?;
        let (target, _) = media::reads::selected_target(&mut db, &round, &item).await?;
        if target.id() != input.target_id {
            return Err(rule("MEDIA_BASIS_CHANGED"));
        }
        let candidates = media::targets::target_candidates(&mut db, &item, &target).await?;
        let reference = input.reference_id.to_string();
        let slot = media::reads::managed_slots(&candidates)
            .find(|slot| slot["object_id"] == reference)
            .ok_or_else(|| rule("ORIGINAL_CLEANED"))?;
        checklist_objects::versions::lock_ticket(
            &mut db,
            project,
            slot["object_ticket_id"].as_str(),
        )
        .await
        .map_err(|error| match error {
            checklist_objects::versions::Error::Missing => rule("ORIGINAL_CLEANED"),
            checklist_objects::versions::Error::Store(error) => error.into(),
            _ => rule("OBJECT_STORE_UNAVAILABLE"),
        })?;
        let original = media::reads::managed_original(&mut db, &target, slot)
            .await?
            .ok_or_else(|| rule("ORIGINAL_CLEANED"))?;
        let data = objects
            .grant(&mut db, &auth, &target, original, seconds)
            .await?;
        db.commit().await?;
        Ok(data)
    }

    /// Run after start_operation and outside the terminal transaction. The runner
    /// must still commit through finish_operation, which owns the original epoch.
    pub async fn prepare_selected(
        &self,
        input: &OperationInput<'_>,
    ) -> Result<Option<PreparedSelection>, Fault> {
        if input.method != Method::Preview
            || Input::of(input.args).map_err(rule)? != Input::SelectedFiles
        {
            return Ok(None);
        }
        let project = input.scope.project().ok_or(Error::InvalidInput)?;
        let (mut db, _) = self.store.begin(Lane::Snapshot).await?;
        let observed = scope(&mut db, input.caller, project).await?;
        if observed != input.scope {
            return Err(rule("MEDIA_CONTEXT_CHANGED"));
        }
        let auth = self.binding(input.caller, observed, input.proof)?;
        if auth.owner != input.proof.is_some() {
            return Err(Error::Unauthorized.into());
        }
        let (round, _) =
            write_round(&mut db, project, &input.args["round_id"], &auth, false).await?;
        let mut rows = files::inspect(&mut db, &round, &input.args["sources"], &auth).await?;
        db.commit().await?;
        let verifier = self
            .objects
            .as_deref()
            .map(|service| service as &dyn files::FileVerifier);
        #[cfg(feature = "media-intake-test-support")]
        let verifier = self.test_verifier.as_deref().or(verifier);
        let verifier = verifier.ok_or_else(|| rule("OBJECT_STORE_UNAVAILABLE"))?;
        tokio::time::timeout(std::time::Duration::from_secs(20), rows.classify(verifier))
            .await
            .map_err(|_| rule("MEDIA_SOURCE_UNAVAILABLE"))?;
        Ok(Some(PreparedSelection {
            command: input.command_id.into(),
            binding: auth.binding,
            intent: crate::admission::CommandDigest::from_normalized(
                input.method.name(),
                Some(project),
                input.args,
            )?,
            rows,
        }))
    }

    fn binding(
        &self,
        caller: Caller<'_>,
        scope: Scope<'_>,
        proof: Option<Uuid>,
    ) -> Result<Admission, Error> {
        let Caller::Issuer {
            principal,
            id,
            kind,
            generation,
            authority_epoch,
        } = caller
        else {
            return Err(Error::Unauthorized);
        };
        let audience = match kind {
            IssuerKind::OwnerDevice => Audience::Owner,
            IssuerKind::AgentSession => Audience::Agent,
            _ => return Err(Error::Unauthorized),
        };
        Ok(Admission {
            binding: json!({"incarnation":self.store.identity().incarnation,"epoch":authority_epoch,"audience":audience,
                "issuer":id,"principal":principal,"generation":generation,"key_version":self.key_version,
                "project":scope.project(),"grant":scope.grant_generation()}),
            principal: principal.into(),
            issuer: id.into(),
            owner: audience == Audience::Owner,
            proof,
            key: self.authoring_key.clone(),
        })
    }

    pub async fn read<'a>(
        &'a self,
        access: &'a str,
        method: Method,
        project: &'a str,
        args: &'a Value,
    ) -> Result<ResourceView, Fault> {
        if !matches!(method, Method::Get | Method::PublicationPreview) {
            return Err(rule("INVALID_INPUT"));
        }
        validate(method, args).map_err(rule)?;
        let audience = audience(access, method)?;
        let subject = self.identity.authenticate(access, audience).await?;
        if audience == Audience::Agent {
            // Keep the broker and workspace capability locked during the read.
            let result = self
                .identity
                .with_agent_authority(
                    access,
                    project,
                    action(method, Permission::Read),
                    async |db| Ok(self.read_bound(db, &subject, method, project, args).await),
                )
                .await?;
            return result;
        }
        let lane = if method == Method::PublicationPreview && args.get("selection_items").is_some()
        {
            Lane::Write
        } else {
            Lane::Snapshot
        };
        let (mut db, _) = self.store.begin(lane).await?;
        let result = self
            .read_bound(&mut db, &subject, method, project, args)
            .await?;
        db.commit().await?;
        Ok(result)
    }

    async fn read_bound(
        &self,
        db: &mut PgConnection,
        subject: &Subject,
        method: Method,
        project: &str,
        args: &Value,
    ) -> Result<ResourceView, Fault> {
        let caller = caller(subject);
        let scope = scope(db, caller, project).await?;
        let auth = self.binding(caller, scope, None)?;
        let (data, etag) = match method {
            Method::Get => {
                let intake = get(db, project, INTAKE, &args["intake_id"]).await?;
                author(&intake, &auth)?;
                let round = get(db, project, media::ROUND, &intake.body["round_id"]).await?;
                super::require_visible(db, &round).await?;
                let data = page::intake(db, &intake, args, &auth, &self.cursor_key).await?;
                (data, intake_etag(&auth, project, &intake)?)
            }
            Method::PublicationPreview if auth.owner => (
                publish::preview(db, project, args, &auth, &self.cursor_key).await?,
                String::new(),
            ),
            _ => return Err(rule("FORBIDDEN")),
        };
        Ok(ResourceView { data, etag })
    }

    pub async fn write<'a>(
        &'a self,
        access: &'a str,
        method: Method,
        project: &'a str,
        args: &'a Value,
        mutation: Mutation<'a>,
    ) -> Result<Receipt, Fault> {
        if matches!(method, Method::Get | Method::PublicationPreview) {
            return Err(rule("INVALID_INPUT"));
        }
        let audience = audience(access, method)?;
        validate(method, args).map_err(rule)?;
        if method == Method::Preview && Input::of(args).map_err(rule)? == Input::SelectedFiles {
            files::validate_sources(&args["sources"])?;
        }
        let subject = self.identity.authenticate(access, audience).await?;
        let work = AdmittedWork {
            service: self.clone(),
            subject,
            method,
            project: project.to_owned(),
            args: args.clone(),
            command_id: mutation.command_id.parse::<CommandId>()?.to_string(),
        };
        let receipt = if audience == Audience::Owner {
            let command = OwnerCommand {
                method: method.name(),
                project: Some(project),
                command_id: mutation.command_id,
                admission: mutation.admission,
                signature: mutation.signature,
                args,
                legacy_digest: None,
                removal_scope: if method == Method::Preview
                    && Input::of(args).ok() == Some(Input::SelectedFiles)
                {
                    RemovalScope::Store
                } else {
                    RemovalScope::Project
                },
                removes_content: false,
            };
            self.identity
                .submit_owner(access, command, move |db, proof| {
                    work.execute(db, Some(proof.proof_id()))
                })
                .await?
        } else {
            if mutation.signature.is_some() {
                return Err(rule("INVALID_INPUT"));
            }
            self.identity
                .submit_agent(
                    access,
                    project,
                    action(method, Permission::Write),
                    mutation.command_id,
                    mutation.admission,
                    args,
                    async move |db| work.execute(db, None).await,
                )
                .await?
        };
        Ok(receipt)
    }

    async fn submit(
        &self,
        db: &mut PgConnection,
        caller: Caller<'_>,
        work: Work<'_>,
        proof: Option<Uuid>,
    ) -> Result<TransactionWork<CommandOutcome>, Error> {
        if work.method.queued() {
            let mut intent = json!({"args":work.args,"owner_proof_id":proof});
            if work.method == Method::Publish && work.args.get("selection").is_some() {
                let scope = scope(db, caller, work.project).await?;
                let auth = self.binding(caller, scope, proof)?;
                match publish::prepare_admission(
                    db,
                    work.project,
                    work.args,
                    &auth,
                    &self.cursor_key,
                )
                .await
                {
                    Ok(Some(pages)) => intent["_publication_pages"] = pages,
                    Ok(None) => {}
                    Err(Fault::Rule(code, details)) => {
                        return Ok(TransactionWork::new(CommandOutcome::Complete(
                            Terminal::Failure {
                                code: code.into(),
                                body: Some(ReceiptBody::Inline(details)),
                            },
                        )));
                    }
                    Err(Fault::Auth(error)) => return Err(error.into()),
                }
            }
            let intent = media::records::body_for_storage(db, &intent).await?;
            return Ok(TransactionWork::new(CommandOutcome::Queue { intent }));
        }
        let scope = scope(db, caller, work.project).await?;
        let result = self
            .apply_operation(
                db,
                OperationInput {
                    method: work.method,
                    scope,
                    caller,
                    args: work.args,
                    command_id: work.command_id,
                    proof,
                    selection: None,
                },
            )
            .await?;
        Ok(TransactionWork {
            outcome: CommandOutcome::Complete(result.outcome),
            events: result.events,
            protected_refcount: result.protected_refcount,
            wake_jobs: result.wake_jobs,
        })
    }

    /// 3I dispatches here inside finish_operation, after rechecking proof, lease and removal epoch.
    pub async fn apply_operation(
        &self,
        db: &mut PgConnection,
        input: OperationInput<'_>,
    ) -> Result<TransactionWork<Terminal>, Error> {
        let OperationInput {
            method,
            scope,
            caller,
            args,
            command_id,
            proof,
            selection,
        } = input;
        let project = scope.project().ok_or(Error::InvalidInput)?;
        let auth = self.binding(caller, scope, proof)?;
        if auth.owner != proof.is_some() {
            return Err(Error::Unauthorized);
        }
        let selected = if let Some(prepared) = selection {
            let digest = crate::admission::CommandDigest::from_normalized(
                method.name(),
                Some(project),
                args,
            )?;
            if prepared.command != command_id
                || prepared.binding != auth.binding
                || prepared.intent != digest
            {
                return Err(Error::Conflict);
            }
            Some(&prepared.rows)
        } else {
            None
        };
        let result = apply(db, method, project, args, &auth, &self.cursor_key, selected).await;
        let data = match result {
            Ok(data) => data,
            Err(Fault::Rule(code, details)) => {
                return Ok(TransactionWork::new(Terminal::Failure {
                    code: code.into(),
                    body: Some(ReceiptBody::Inline(details)),
                }));
            }
            Err(Fault::Auth(error)) => return Err(error.into()),
        };
        let family = if method == Method::Publish {
            media::ROUND
        } else {
            INTAKE
        };
        let generation = auth.binding["generation"].as_i64().ok_or(Error::Conflict)?;
        let id = data["id"].as_str().ok_or(Error::Conflict)?;
        let revision = data["revision"].as_i64().ok_or(Error::Conflict)?;
        let actor = Actor {
            principal: auth.principal,
            issuer: auth.issuer,
            generation,
            key_version: self.key_version,
            proof,
            command_id: command_id.into(),
        };
        let event = actor.event(project, id, family, method.name(), revision, json!({}));
        let body = media::records::body_for_storage(db, &data).await?;
        let mut transaction = TransactionWork::new(Terminal::Success(body));
        transaction.events.push(event);
        Ok(transaction)
    }

    /// The differential harness and 3I can turn a scoped payload receipt into its original reply.
    pub async fn inline_receipt<'a>(
        &'a self,
        access: &'a str,
        method: Method,
        project: &'a str,
        mut receipt: Receipt,
    ) -> Result<Receipt, Fault> {
        use crate::admission::{Operation, OperationState};
        let result = match &mut receipt.outcome {
            ReceiptOutcome::Terminal(Terminal::Success(body))
            | ReceiptOutcome::Operation(Operation {
                state: OperationState::Succeeded(body),
                ..
            }) => body,
            _ => return Ok(receipt),
        };
        let ReceiptBody::Payload(payload) = *result else {
            return Ok(receipt);
        };
        let audience = audience(access, method)?;
        let subject = self.identity.authenticate(access, audience).await?;
        let read = async |db: &mut PgConnection| {
            scope(db, caller(&subject), project).await?;
            let id: Option<Uuid> = sqlx::query_scalar(
                "SELECT payload_id FROM checklist.commands WHERE principal=$1 AND project_id=$2
                 AND method=$3 AND command_id=$4 AND state='succeeded'
                 AND (replay_until > clock_timestamp() OR protected_refcount > 0)",
            )
            .bind(&subject.principal)
            .bind(project)
            .bind(method.name())
            .bind(&receipt.command_id)
            .fetch_optional(&mut *db)
            .await?
            .flatten();
            if id != Some(payload) {
                return Err(Error::ResultExpired);
            }
            crate::projects::read_receipt_payload(db, payload).await
        };
        let data = if audience == Audience::Agent {
            self.identity
                .with_agent_authority(access, project, action(method, Permission::Write), read)
                .await?
        } else {
            let (mut db, _) = self.store.begin(Lane::Snapshot).await?;
            let data = read(&mut db).await?;
            db.commit().await?;
            data
        };
        *result = ReceiptBody::Inline(data);
        Ok(receipt)
    }
}

#[derive(Clone, Copy)]
struct Work<'a> {
    method: Method,
    project: &'a str,
    args: &'a Value,
    command_id: &'a str,
}

struct AdmittedWork {
    service: MediaIntake,
    subject: Subject,
    method: Method,
    project: String,
    args: Value,
    command_id: String,
}

impl AdmittedWork {
    fn execute<'db>(
        &self,
        db: &'db mut PgConnection,
        proof: Option<Uuid>,
    ) -> crate::identity::CommandFuture<'db> {
        let service = self.service.clone();
        let subject = duplicate(&self.subject);
        let method = self.method;
        let project = self.project.clone();
        let args = self.args.clone();
        let command_id = self.command_id.clone();
        Box::pin(async move {
            service
                .submit(
                    db,
                    caller(&subject),
                    Work {
                        method,
                        project: &project,
                        args: &args,
                        command_id: &command_id,
                    },
                    proof,
                )
                .await
        })
    }
}

fn action(method: Method, permission: Permission) -> AgentAction {
    AgentAction {
        method: method.name(),
        capability: method.name(),
        role: "worker",
        permission,
    }
}

fn audience(access: &str, method: Method) -> Result<Audience, Fault> {
    if access.starts_with("owner.access.") {
        Ok(Audience::Owner)
    } else if access.starts_with("agent.access.") {
        if method.worker() {
            Ok(Audience::Agent)
        } else {
            Err(rule("FORBIDDEN"))
        }
    } else {
        Err(AuthError::Unauthenticated.into())
    }
}

fn caller(subject: &Subject) -> Caller<'_> {
    Caller::Issuer {
        principal: &subject.principal,
        id: &subject.id,
        generation: subject.generation,
        authority_epoch: subject.epoch,
        kind: if subject.audience == Audience::Owner {
            IssuerKind::OwnerDevice
        } else {
            IssuerKind::AgentSession
        },
    }
}

fn duplicate(subject: &Subject) -> Subject {
    Subject {
        audience: subject.audience,
        id: subject.id.clone(),
        principal: subject.principal.clone(),
        generation: subject.generation,
        epoch: subject.epoch,
    }
}

async fn scope<'a>(
    db: &mut PgConnection,
    caller: Caller<'_>,
    project: &'a str,
) -> Result<Scope<'a>, Error> {
    let Caller::Issuer { id, .. } = caller else {
        return Err(Error::Unauthorized);
    };
    let current_epoch: i64 = sqlx::query_scalar(
        "SELECT authority_epoch::bigint FROM checklist.installation WHERE singleton",
    )
    .fetch_one(&mut *db)
    .await?;
    check_caller(db, current_epoch, caller, Scope::Installation).await?;
    let grant_generation: i64 = sqlx::query_scalar(
        "SELECT generation::bigint FROM checklist.project_grants WHERE issuer_id=$1 AND project_id=$2 AND revoked_at IS NULL FOR SHARE",
    ).bind(id).bind(project).fetch_optional(&mut *db).await?.ok_or(Error::Unauthorized)?;
    Ok(Scope::Project {
        id: project,
        grant_generation,
    })
}

async fn apply(
    db: &mut PgConnection,
    method: Method,
    project: &str,
    args: &Value,
    auth: &Admission,
    cursor_key: &ring::aead::LessSafeKey,
    selected: Option<&files::SelectionRows>,
) -> Result<Value, Fault> {
    validate(method, args).map_err(rule)?;
    crate::projects::lock_project_work(db, project).await?;
    let policy: Value = sqlx::query_scalar(
        "SELECT jsonb_build_object('archived',archived,'agent_rule_changes',agent_rule_changes,
                'brief',details->'brief','pinned_decisions',details->'pinned_decisions')
           FROM checklist.projects WHERE id=$1 FOR NO KEY UPDATE",
    )
    .bind(project)
    .fetch_optional(&mut *db)
    .await?
    .ok_or(Error::NotFound)?;
    if policy["archived"] == true {
        return Err(rule("PROJECT_ARCHIVED"));
    }
    if method == Method::Publish {
        if !auth.owner && policy["agent_rule_changes"] == "owner_only" {
            return Err(rule("HUMAN_CHANNEL_REQUIRED"));
        }
        return publish::apply(db, project, args, auth, &policy, cursor_key).await;
    }
    if let Some(tag) = args.get("if_match") {
        let intake = get(db, project, INTAKE, &args["intake_id"]).await?;
        author(&intake, auth)?;
        super::exact_revision(args, &intake)?;
        let current = intake_etag(auth, project, &intake)?;
        if tag.as_str() != Some(&current) {
            return Err(Fault::Rule(
                "REVISION_CONFLICT",
                json!({"current_revision":intake.revision()}),
            ));
        }
    }
    let intake = plans::write(db, method, project, args, auth, selected).await?;
    page::intake(db, &intake, &json!({}), auth, cursor_key).await
}

// Only a complete, cursorless GET emits this validator. Its projection is
// identical for every limit that fits, and intake mutations advance the head.
fn intake_etag(auth: &Admission, project: &str, intake: &super::Record) -> Result<String, Error> {
    resource_etag(
        &auth.binding,
        Method::Get.name(),
        Some(project),
        &json!({"intake_id":intake.id()}),
        &json!({"revision":intake.revision()}),
        Some("media-intake:complete:v2"),
    )
}
