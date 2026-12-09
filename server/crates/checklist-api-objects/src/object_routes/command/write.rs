use super::{
    super::missing::{self, Inspected},
    Caller, Failure, Intent,
    interrupted::InterruptedUpload,
};
use checklist_domain::identity::{Permission, identifier_valid};
use checklist_object_operations::{
    backend::Maintenance,
    uploads::Reserve,
    versions::{Error as ObjectsError, Issuer, Kind, Objects, attachment_changes},
};
use checklist_object_recovery::cleanup::UploadQuotaCleanup;
use checklist_store_admission::{
    CommandOutcome, Receipt, ReceiptBody, RemovalScope, Terminal, TransactionWork,
};
use checklist_store_core::Error;
use checklist_store_runtime::events::EventDraft;
use checklist_store_runtime::identity::{
    AgentAction, AgentCommand, IdentityService, Mutation, OwnerCommand,
};
use serde_json::{Value, json};
use sqlx::{Acquire, PgConnection};
use std::sync::Arc;
use uuid::Uuid;

#[derive(Clone)]
struct Write {
    objects: Arc<Objects>,
    project: String,
    issuer: String,
    principal: String,
    owner: bool,
    action: AgentAction,
    intent: Intent,
    proof_digest: Option<String>,
    missing: Option<Inspected>,
    interrupted: Option<InterruptedUpload>,
    cleanup: Option<UploadQuotaCleanup>,
}

impl Write {
    async fn apply(
        self,
        db: &mut PgConnection,
        proof: Option<Uuid>,
    ) -> Result<TransactionWork<CommandOutcome>, Error> {
        let Self {
            objects,
            project,
            issuer,
            principal,
            owner,
            action,
            intent,
            proof_digest,
            missing,
            interrupted,
            cleanup,
        } = self;
        let issuer = Issuer {
            id: &issuer,
            owner,
            capability: action.capability,
            write: action.permission == Permission::Write,
        };
        let project = project.as_str();
        let data = match &intent {
            Intent::Reserve(args) => {
                if let Some(cleanup) = cleanup {
                    let scope = (&*objects, project, &issuer);
                    return reserve_with_cleanup(db, scope, (&intent, args), interrupted, cleanup)
                        .await;
                }
                reserve(db, (&objects, project, &issuer), args, interrupted.as_ref()).await
            }
            Intent::Lease(args) => objects
                .lease(db, project, &issuer, args)
                .await
                .map(|lease| json!(lease)),
            Intent::Release(args) => objects
                .release_reader(db, project, &issuer, &args.read_hold_id)
                .await
                .map(|state| json!({ "read_hold_id": args.read_hold_id, "state": state })),
            Intent::Commit(..) | Intent::Add(..) => {
                return queue_upload(db, (&objects, project, &issuer), &intent, proof_digest).await;
            }
            Intent::Update(args) => attachment_changes::update(db, project, &issuer, args).await,
            Intent::Settle(args, original) => {
                let result = missing::settle(
                    db,
                    project,
                    &issuer,
                    args,
                    missing.as_ref().ok_or(Error::InvalidInput)?,
                )
                .await;
                return finish_settlement(&intent, result, (project, principal, proof), *original);
            }
        };
        finish_write(&intent, data)
    }
}

async fn reserve_with_cleanup(
    db: &mut PgConnection,
    scope: (&Objects, &str, &Issuer<'_>),
    (intent, args): (&Intent, &Reserve),
    interrupted: Option<InterruptedUpload>,
    cleanup: UploadQuotaCleanup,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    let (_, project, issuer) = scope;
    let reclaimed = match cleanup
        .reclaim(db, project, issuer, args.task_id.as_deref())
        .await
    {
        Ok(reclaimed) => reclaimed,
        Err(error) => return finish_write(intent, Err(error)),
    };
    let mut attempt = db.begin().await?;
    let data = reserve(&mut attempt, scope, args, interrupted.as_ref()).await;
    if data.is_ok() {
        attempt.commit().await?;
    } else {
        attempt.rollback().await?;
    }
    match data {
        Err(error @ ObjectsError::UploadQuota(..)) if reclaimed => {
            let (code, body) = write_failure(error);
            Ok(TransactionWork::new(
                CommandOutcome::RejectAfterMaintenance { code, body },
            ))
        }
        result => finish_write(intent, result),
    }
}

async fn reserve(
    db: &mut PgConnection,
    (objects, project, issuer): (&Objects, &str, &Issuer<'_>),
    args: &Reserve,
    interrupted: Option<&InterruptedUpload>,
) -> Result<Value, ObjectsError> {
    let first = objects.reserve(db, project, issuer, args).await;
    match (first, interrupted) {
        (Err(quota @ ObjectsError::UploadQuota(..)), Some(interrupted)) => {
            interrupted
                .resolve(db, (project, issuer), args, quota)
                .await
        }
        (result, _) => result.map(|upload| json!(upload)),
    }
}

async fn queue_upload(
    db: &mut PgConnection,
    (objects, project, issuer): (&Objects, &str, &Issuer<'_>),
    intent: &Intent,
    proof_digest: Option<String>,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    let proof = proof_digest.ok_or(Error::AdmissionRequired)?;
    let (eligible, args) = match intent {
        Intent::Commit(upload, command, _) => (
            objects
                .check_commit(db, project, issuer, *upload, *command)
                .await,
            json!({"upload_id":upload,"proof_digest":proof}),
        ),
        Intent::Add(command, input) => (
            input.check(objects, db, project, issuer, *command).await,
            input.intent(proof),
        ),
        _ => return Err(Error::InvalidInput),
    };
    match eligible {
        Ok(()) => Ok(TransactionWork::new(CommandOutcome::Queue {
            intent: ReceiptBody::Inline(args),
        })),
        Err(error) => finish_write(intent, Err(error)),
    }
}

fn finish_settlement(
    intent: &Intent,
    result: Result<(Value, bool), ObjectsError>,
    (project, principal, proof): (&str, String, Option<Uuid>),
    original: bool,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    let event = result
        .as_ref()
        .ok()
        .filter(|(_, changed)| *changed)
        .map(|(data, _)| {
            let kind = if original {
                "attachment_original_loss_settled"
            } else {
                "storage_managed_file_loss_settled"
            };
            let entity = data["task_id"]
                .as_str()
                .or_else(|| data["attachment_id"].as_str())
                .or_else(|| data["record_id"].as_str());
            let global = data["family"] == "historical_backup_catalog";
            EventDraft {
                id: Uuid::new_v4(),
                project_id: (!global).then(|| project.into()),
                entity_id: entity.map(str::to_owned),
                actor: principal,
                kind: kind.into(),
                entity_kind: None,
                entity_revision: None,
                visibility: if global { "owner" } else { "project" }.into(),
                visibility_key: None,
                owner_proof_id: proof,
                payload: data.clone(),
            }
        });
    let mut work = finish_write(intent, result.map(|(value, _)| value))?;
    work.events.extend(event);
    Ok(work)
}

fn finish_write(
    intent: &Intent,
    data: Result<Value, ObjectsError>,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    let terminal = match data {
        Ok(data) => Terminal::Success(ReceiptBody::Inline(data)),
        Err(ObjectsError::Store(error)) => return Err(error.into()),
        // A retryable admission whose staging transfer has not ended does not
        // consume the client's command UUID.
        Err(ObjectsError::InFlight) if matches!(intent, Intent::Commit(..) | Intent::Add(..)) => {
            return Err(Error::LeaseLost);
        }
        Err(error) => {
            let (code, body) = write_failure(error);
            Terminal::Failure { code, body }
        }
    };
    Ok(TransactionWork::new(CommandOutcome::Complete(terminal)))
}

fn write_failure(error: ObjectsError) -> (String, Option<ReceiptBody>) {
    let fault = Failure::from(error);
    (
        fault.code,
        Some(ReceiptBody::Inline(json!({
            "status": fault.status.as_u16(), "details": fault.details
        }))),
    )
}

pub(super) struct Submission<'a> {
    pub(super) caller: &'a Caller<'a>,
    pub(super) identity: &'a IdentityService,
    pub(super) objects: &'a Arc<Objects>,
    pub(super) project: &'a str,
    pub(super) intent: &'a Intent,
    pub(super) args: &'a Value,
    pub(super) mutation: Mutation<'a>,
    pub(super) proof_digest: Option<String>,
    pub(super) maintenance: Option<&'a Maintenance>,
}

impl Submission<'_> {
    async fn observe_interrupted(&self, issuer: &Issuer<'_>) -> Option<InterruptedUpload> {
        let Intent::Reserve(args) = self.intent else {
            return None;
        };
        if args.kind != Kind::SourceCapture
            || args.object_series_id.is_some()
            || args.size > args.kind.max_bytes()
        {
            return None;
        }
        let maintenance = self.maintenance?;
        let (db, _) = self
            .identity
            .authenticate_transaction(self.caller.access, self.caller.subject.audience())
            .await
            .ok()?;
        InterruptedUpload::inspect(maintenance, db, self.project, issuer, args)
            .await
            .ok()
            .flatten()
    }

    async fn observe_missing(&self, issuer: &Issuer<'_>) -> Result<Option<Inspected>, Failure> {
        let Intent::Settle(selector, _) = self.intent else {
            return Ok(None);
        };
        super::super::missing::observe(
            self.identity,
            self.objects,
            self.caller,
            issuer,
            self.project,
            selector,
        )
        .await
        .map(Some)
    }
}

pub(super) async fn submit(input: Submission<'_>) -> Result<(Receipt, AgentAction), Failure> {
    let Submission {
        caller,
        objects,
        project,
        intent,
        proof_digest,
        ..
    } = &input;
    let command_id = input.mutation.command_id;
    if !identifier_valid(project) {
        return Err(Failure::invalid());
    }
    let issuer = caller.issuer(intent.capability(), intent.writes());
    let agent_action = AgentAction {
        method: intent.method(),
        capability: intent.capability(),
        role: "worker",
        permission: if intent.writes() {
            Permission::Write
        } else {
            Permission::Read
        },
    };
    let agent_action = caller.action(input.identity, project, agent_action).await?;
    let cleanup = if matches!(intent, Intent::Reserve(_)) {
        UploadQuotaCleanup::inspect(objects, project, &issuer).await?
    } else {
        None
    };
    let missing = input.observe_missing(&issuer).await?;
    let work = Write {
        objects: (*objects).clone(),
        project: (*project).to_owned(),
        issuer: issuer.id.to_owned(),
        principal: caller.subject.principal().to_owned(),
        owner: issuer.owner,
        action: agent_action,
        intent: (*intent).clone(),
        proof_digest: proof_digest.clone(),
        missing,
        interrupted: input.observe_interrupted(&issuer).await,
        cleanup,
    };
    let receipt = write_receipt(&input, issuer.owner, agent_action, work)
        .await
        .map_err(|failure| {
            if failure.code == "COMMAND_ADMISSION_REQUIRED"
                || failure.code == "OBJECT_TRANSFER_IN_FLIGHT" && matches!(intent, Intent::Add(..))
            {
                failure.with_command(command_id.to_owned(), "unknown")
            } else {
                failure
            }
        })?;
    Ok((receipt, agent_action))
}

async fn write_receipt(
    input: &Submission<'_>,
    owner: bool,
    agent_action: AgentAction,
    work: Write,
) -> Result<Receipt, Failure> {
    let Submission {
        caller,
        identity,
        project,
        intent,
        args,
        mutation,
        ..
    } = input;
    let Mutation {
        command_id,
        admission,
        signature,
    } = *mutation;
    if owner {
        identity
            .submit_owner(
                caller.access,
                OwnerCommand {
                    method: intent.method(),
                    project: Some(project),
                    command_id,
                    admission,
                    signature,
                    args,
                    legacy_digest: None,
                    removal_scope: RemovalScope::Project,
                    removes_content: false,
                },
                move |db, owner| Box::pin(work.clone().apply(db, Some(owner.proof_id()))),
            )
            .await
            .map_err(Failure::from)
    } else {
        if signature.is_some() {
            return Err(Failure::invalid());
        }
        identity
            .submit_agent(
                caller.access,
                AgentCommand {
                    project,
                    action: agent_action,
                    mutation: Mutation {
                        command_id,
                        admission,
                        signature: None,
                    },
                    args,
                },
                async move |db| work.clone().apply(db, None).await,
            )
            .await
            .map_err(Failure::from)
    }
}
