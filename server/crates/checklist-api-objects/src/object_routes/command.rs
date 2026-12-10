mod interrupted;
mod projection;
mod staged;
mod wire;
mod write;
use super::{
    AttachmentCommandFailure, Caller, Failure, ObjectCommands, Routes, append_transfer,
    missing::Settlement, scalar_header,
};
use crate::identity::owner_headers;
use axum::{
    body::Body,
    extract::Request,
    http::{Extensions, request::Parts},
    response::Response,
};
use checklist_object_operations::{
    backend::Maintenance,
    reads::Read,
    uploads::{CommitOperation, Reserve, commit_proof_digest, lock_commit_scope},
    versions::{Issuer, MAX_RANGE_BYTES, Objects, attachment_changes::Update},
};
use checklist_store_admission::{OperationState, Receipt, ReceiptOutcome};
use checklist_store_core::Error;
use checklist_store_runtime::identity::{AgentAction, IdentityService, Mutation};
use projection::project_result;
use serde::Deserialize;
use serde_json::Value;
use staged::Add;
use std::sync::Arc;
use uuid::Uuid;
use wire::command_input;
use write::{Submission, submit};

pub(super) enum Action {
    Reserve(String),
    Commit(String, Uuid),
    Read,
    Release,
    Add,
    Update,
    SettleOriginal,
    SettleStorage,
}

#[derive(Clone)]
enum Intent {
    Reserve(Reserve),
    Commit(Uuid, Uuid, &'static str),
    Lease(Read),
    Release(Release),
    Add(Uuid, Add),
    Update(Update),
    Settle(Settlement, bool),
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Release {
    read_hold_id: String,
}

impl Intent {
    fn method(&self) -> &'static str {
        match self {
            Self::Reserve(_) => "upload_reserve",
            Self::Commit(..) => "upload_commit",
            Self::Lease(_) => "attachment_read",
            Self::Release(_) => "attachment_read_release",
            Self::Add(..) => "attachment_add",
            Self::Update(_) => "attachment_update",
            Self::Settle(_, true) => "attachment_missing_settle",
            Self::Settle(_, false) => "storage_missing_settle",
        }
    }

    fn capability(&self) -> &'static str {
        match self {
            Self::Reserve(reservation)
                if reservation.kind
                    == checklist_object_operations::versions::Kind::ProjectImport =>
            {
                "import_preview"
            }
            Self::Reserve(reservation)
                if reservation.kind == checklist_object_operations::versions::Kind::ProjectIcon =>
            {
                "project_icon_import"
            }
            Self::Reserve(_) => "attachment_add",
            Self::Commit(_, _, capability) => capability,
            _ => self.method(),
        }
    }

    fn writes(&self) -> bool {
        !matches!(self, Self::Lease(_))
    }
}

/// A validated attachment intent with its original command digest input.
pub struct AttachmentCommand {
    intent: Intent,
    args: Value,
}

impl AttachmentCommand {
    pub fn add(args: Value, command: Uuid) -> Result<Self, AttachmentCommandFailure> {
        let request = Add::parse(args.clone())?;
        Ok(Self {
            intent: Intent::Add(command, request),
            args,
        })
    }

    pub fn update(args: Value) -> Result<Self, AttachmentCommandFailure> {
        let update = Update::parse(args.clone())?;
        Ok(Self {
            intent: Intent::Update(update),
            args,
        })
    }

    pub fn settle_original(args: Value) -> Result<Self, AttachmentCommandFailure> {
        Self::missing_settlement(args, true)
    }

    pub fn settle_storage(args: Value) -> Result<Self, AttachmentCommandFailure> {
        Self::missing_settlement(args, false)
    }

    fn missing_settlement(args: Value, original: bool) -> Result<Self, AttachmentCommandFailure> {
        let selector = Settlement::parse(args.clone(), original)?;
        Ok(Self {
            intent: Intent::Settle(selector, original),
            args,
        })
    }

    pub fn read(args: Value) -> Result<Self, AttachmentCommandFailure> {
        let request: Read = serde_json::from_value(args.clone()).map_err(|_| Failure::invalid())?;
        if args.get("object_version").is_some()
            && request.object_version.is_none_or(|version| version <= 0)
        {
            return Err(Failure::invalid());
        }
        Ok(Self {
            intent: Intent::Lease(request),
            args,
        })
    }

    /// Apply broker read mode (whole-object streaming or bounded initial range) without changing the arguments digest.
    pub fn apply_read_mode(mut self, bounded: bool, stream_whole: bool) -> Self {
        if let Intent::Lease(read) = &mut self.intent
            && self.args.get("offset").is_none() && self.args.get("length").is_none()
        {
            if stream_whole { read.stream_whole = true; }
            else if bounded { (read.offset, read.length) = (Some(0), Some(MAX_RANGE_BYTES)); }
        }
        self
    }

    pub fn release(args: Value) -> Result<Self, AttachmentCommandFailure> {
        let release: Release =
            serde_json::from_value(args.clone()).map_err(|_| Failure::invalid())?;
        Ok(Self {
            intent: Intent::Release(release),
            args,
        })
    }
}

impl ObjectCommands {
    /// Submit an attachment tool through the same authority, admission and
    /// live transfer projection as the HTTP object route.
    pub async fn attachment(
        &self,
        access: &str,
        project: &str,
        command: AttachmentCommand,
        mutation: Mutation<'_>,
    ) -> Result<Value, AttachmentCommandFailure> {
        let caller = Caller::from_access(&self.identity, access).await?;
        let proof_digest = mutation.admission.and_then(commit_proof_digest);
        let (receipt, agent_action) = submit(Submission {
            caller: &caller,
            identity: &self.identity,
            objects: &self.objects,
            project,
            intent: &command.intent,
            args: &command.args,
            mutation,
            proof_digest: proof_digest.clone(),
            maintenance: None,
        })
        .await?;
        let issuer = caller.issuer(command.intent.capability(), command.intent.writes());
        let receipt = settle_commit(
            self,
            &caller,
            &issuer,
            (&command.intent, project),
            (proof_digest, agent_action, None),
            receipt,
        )
        .await?;
        project_result(self, &caller, &issuer, project, &command.intent, receipt).await
    }
}

pub(super) async fn handle(routes: Routes, action: Action, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let commands = &routes.commands;
    let admitted = match action {
        Action::Commit(project, upload) => {
            admit_commit(
                &commands.identity,
                &commands.objects,
                project,
                upload,
                &parts,
                body,
            )
            .await
        }
        action => {
            admit(
                &commands.identity,
                &commands.objects,
                action,
                &parts,
                body,
                Some(&routes.maintenance),
            )
            .await
        }
    };
    let result = match admitted {
        Ok(admitted) => respond_to_admission(&routes, &parts.extensions, admitted).await,
        Err(error) => Err(error),
    };
    routes.respond(&parts.extensions, result)
}

async fn respond_to_admission(
    routes: &Routes,
    extensions: &Extensions,
    admitted: Admitted<'_>,
) -> Result<Value, Failure> {
    let commands = &routes.commands;
    let Admitted {
        caller,
        project,
        intent,
        proof_digest,
        agent_action,
        receipt,
    } = admitted;
    let project = project.as_str();
    let issuer = caller.issuer(intent.capability(), intent.writes());
    let receipt = settle_commit(
        commands,
        &caller,
        &issuer,
        (&intent, project),
        (
            proof_digest,
            agent_action,
            Some((routes.reserve, extensions)),
        ),
        receipt,
    )
    .await?;
    project_result(commands, &caller, &issuer, project, &intent, receipt).await
}

async fn settle_commit(
    commands: &ObjectCommands,
    caller: &Caller<'_>,
    issuer: &Issuer<'_>,
    (intent, project): (&Intent, &str),
    (proof_digest, agent_action, budget): (Option<String>, AgentAction, Option<DecodeBudget<'_>>),
    receipt: Receipt,
) -> Result<Receipt, Failure> {
    let ReceiptOutcome::Operation(operation) = &receipt.outcome else {
        return Ok(receipt);
    };
    let (upload, command) = match intent {
        Intent::Commit(upload, command, _) => (*upload, *command),
        Intent::Add(command, input) => (input.staged_upload, *command),
        _ => return Ok(receipt),
    };
    if !matches!(
        operation.state,
        OperationState::Queued | OperationState::Running
    ) {
        return Ok(receipt);
    }
    drive_upload_commit(
        commands,
        caller,
        issuer,
        project,
        CommitOperation {
            id: operation.id,
            command,
            upload,
        },
        (proof_digest.as_deref().unwrap_or_default(), budget),
    )
    .await
    .map_err(|failure| failure.with_command(receipt.command_id.clone(), "unknown"))?;
    let updated = if issuer.owner {
        commands
            .identity
            .owner_receipt(caller.access, Some(project), &receipt.command_id)
            .await?
    } else {
        commands
            .identity
            .agent_receipt(caller.access, project, agent_action, &receipt.command_id)
            .await?
    };
    Ok(updated)
}

pub struct Admitted<'a> {
    caller: Caller<'a>,
    project: String,
    intent: Intent,
    proof_digest: Option<String>,
    agent_action: AgentAction,
    pub receipt: Receipt,
}

async fn admit<'a>(
    identity: &IdentityService,
    objects: &Arc<Objects>,
    action: Action,
    parts: &'a Parts,
    body: Body,
    maintenance: Option<&Maintenance>,
) -> Result<Admitted<'a>, Failure> {
    let caller = Caller::authenticate(identity, &parts.headers).await?;
    let (command_wire, command, project, normalized) = command_input(&action, parts, body).await?;
    let project = project.as_str();
    let intent = match action {
        Action::Reserve(_) => Intent::Reserve(
            serde_json::from_value(normalized.clone()).map_err(|_| Failure::invalid())?,
        ),
        Action::Commit(_, upload) => {
            let issuer = caller.issuer("attachment_add", true);
            let capability = identity
                .upload_commit_capability(project, issuer.id, upload)
                .await?;
            Intent::Commit(upload, command.as_uuid(), capability)
        }
        Action::Read => AttachmentCommand::read(normalized.clone())?.intent,
        Action::Release => AttachmentCommand::release(normalized.clone())?.intent,
        Action::Add => AttachmentCommand::add(normalized.clone(), command.as_uuid())?.intent,
        Action::Update => AttachmentCommand::update(normalized.clone())?.intent,
        Action::SettleOriginal => AttachmentCommand::settle_original(normalized.clone())?.intent,
        Action::SettleStorage => AttachmentCommand::settle_storage(normalized.clone())?.intent,
    };
    let admission = scalar_header(&parts.headers, "checklist-command-admission")?;
    let proof_digest = admission.and_then(commit_proof_digest);
    let signature = owner_headers(&parts.headers)?;
    let (receipt, agent_action) = submit(Submission {
        caller: &caller,
        identity,
        objects,
        project,
        intent: &intent,
        args: &normalized,
        mutation: Mutation {
            command_id: &command_wire,
            admission,
            signature: signature.as_ref(),
        },
        proof_digest: proof_digest.clone(),
        maintenance,
    })
    .await?;
    Ok(Admitted {
        caller,
        project: project.to_owned(),
        intent,
        proof_digest,
        agent_action,
        receipt,
    })
}

/// Admit an HTTP upload commit through the same signed command path used by the router.
pub async fn admit_commit<'a>(
    identity: &IdentityService,
    objects: &Arc<Objects>,
    project: String,
    upload: Uuid,
    parts: &'a Parts,
    body: Body,
) -> Result<Admitted<'a>, AttachmentCommandFailure> {
    admit(
        identity,
        objects,
        Action::Commit(project, upload),
        parts,
        body,
        None,
    )
    .await
}

type DecodeBudget<'a> = (checklist_api_base::ReserveOutput, &'a Extensions);

async fn drive_upload_commit(
    routes: &ObjectCommands,
    caller: &Caller<'_>,
    issuer: &Issuer<'_>,
    project: &str,
    operation: CommitOperation,
    (proof_digest, budget): (&str, Option<DecodeBudget<'_>>),
) -> Result<(), Failure> {
    let begin = async || {
        let mut db = routes.transaction().await?;
        lock_commit_scope(&mut db, project).await?;
        routes.authorize(&mut db, caller, issuer, project).await?;
        Ok::<_, Failure>(db)
    };
    let mut db = begin().await?;
    let plan = routes
        .objects
        .start_commit_operation(&mut db, project, issuer, operation, proof_digest)
        .await?;
    db.commit().await.map_err(Error::from)?;
    if let Some(plan) = plan {
        let result = routes
            .objects
            .copy_with_reservation(&plan, |bytes| {
                budget.and_then(|(reserve, ext)| reserve(ext, bytes))
            })
            .await?;
        let mut db = begin().await?;
        routes
            .objects
            .finish_commit_operation(&mut db, project, issuer, operation, result)
            .await?;
        db.commit().await.map_err(Error::from)?;
    }
    Ok(())
}

#[cfg(test)]
mod attachment_command_tests {
    use super::Intent;
    use crate::object_routes::AttachmentCommand;
    use serde_json::json;

    #[test]
    fn attachment_facade_preserves_the_normalized_admission_intent() {
        let args = json!({"attachment_id":"fixture","object_version":2,"offset":7,"length":5});
        let command = AttachmentCommand::read(args.clone()).unwrap();
        assert_eq!(command.args, args);
        let Intent::Lease(read) = command.intent else {
            panic!("attachment read intent");
        };
        assert_eq!(
            (read.object_version, read.offset, read.length),
            (Some(2), Some(7), Some(5))
        );
        assert!(AttachmentCommand::read(json!({"attachment_id":"fixture"})).is_ok());
        for version in [json!(null), json!(0), json!(-1), json!(1.25), json!("2")] {
            assert!(
                AttachmentCommand::read(
                    json!({"attachment_id":"fixture","object_version":version})
                )
                .is_err()
            );
        }
        let args = json!({"read_hold_id":"fixture-hold"});
        let release = AttachmentCommand::release(args.clone()).unwrap();
        assert_eq!(release.args, args);
        assert_eq!(release.intent.method(), "attachment_read_release");
        assert!(
            AttachmentCommand::release(json!({"read_hold_id":"fixture-hold","project_id":"other"}))
                .is_err()
        );
    }
}
