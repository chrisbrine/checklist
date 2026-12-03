use super::{
    AttachmentCommandFailure, Caller, Failure, ObjectCommands, Routes, append_transfer,
    scalar_header, strict_json::StrictJson,
};
use crate::identity::owner_headers;
use axum::{
    body::{Body, to_bytes},
    extract::Request,
    http::{StatusCode, header, request::Parts},
    response::Response,
};
use checklist_domain::identity::{Permission, identifier_valid};
use checklist_objects::{
    reads::{Lease, Read},
    uploads::{CommitOperation, Reserve, Upload, commit_proof_digest, lock_commit_scope},
    versions::{Error as ObjectsError, Issuer, Objects},
};
use checklist_store::{
    Error,
    admission::{
        CommandId, CommandOutcome, OperationState, Receipt, ReceiptBody, ReceiptOutcome,
        RemovalScope, Terminal, TransactionWork,
    },
    identity::{AgentAction, IdentityService, Mutation, OwnerCommand},
};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::PgConnection;
use std::sync::Arc;
use uuid::Uuid;

pub(super) enum Action {
    Reserve(String),
    Commit(String, Uuid),
    Read,
    Release,
}

#[derive(Clone)]
enum Intent {
    Reserve(Reserve),
    Commit(Uuid, Uuid, &'static str),
    Lease(Read),
    Release(Release),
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
        }
    }

    fn capability(&self) -> &'static str {
        match self {
            Self::Reserve(reservation)
                if reservation.kind == checklist_objects::versions::Kind::ProjectImport =>
            {
                "import_preview"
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
        let (receipt, _) = submit(Submission {
            caller: &caller,
            identity: &self.identity,
            objects: &self.objects,
            project,
            intent: &command.intent,
            args: &command.args,
            mutation,
            proof_digest,
        })
        .await?;
        let issuer = caller.issuer(command.intent.capability(), command.intent.writes());
        project_result(self, &caller, &issuer, project, &command.intent, receipt).await
    }
}

pub(super) async fn handle(routes: Routes, action: Action, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let result = async {
        let Admitted {
            caller,
            project,
            intent,
            proof_digest,
            agent_action,
            receipt,
        } = admit(
            &routes.commands.identity,
            &routes.commands.objects,
            action,
            &parts,
            body,
        )
        .await?;
        let project = project.as_str();
        let issuer = caller.issuer(intent.capability(), intent.writes());
        let receipt = match (&intent, &receipt.outcome) {
            (Intent::Commit(upload, command, _), ReceiptOutcome::Operation(operation))
                if matches!(
                    operation.state,
                    OperationState::Queued | OperationState::Running
                ) =>
            {
                drive_upload_commit(
                    &routes.commands,
                    &caller,
                    &issuer,
                    project,
                    CommitOperation {
                        id: operation.id,
                        command: *command,
                        upload: *upload,
                    },
                    proof_digest.as_deref().unwrap_or_default(),
                )
                .await
                .map_err(|failure| failure.with_command(receipt.command_id.clone(), "unknown"))?;
                if issuer.owner {
                    routes
                        .commands
                        .identity
                        .owner_receipt(caller.access, Some(project), &receipt.command_id)
                        .await?
                } else {
                    routes
                        .commands
                        .identity
                        .agent_receipt(caller.access, project, agent_action, &receipt.command_id)
                        .await?
                }
            }
            _ => receipt,
        };
        project_result(
            &routes.commands,
            &caller,
            &issuer,
            project,
            &intent,
            receipt,
        )
        .await
    }
    .await;
    routes.respond(&parts.extensions, result)
}

struct Admitted<'a> {
    caller: Caller<'a>,
    project: String,
    intent: Intent,
    proof_digest: Option<String>,
    agent_action: AgentAction,
    receipt: Receipt,
}

async fn admit<'a>(
    identity: &IdentityService,
    objects: &Arc<Objects>,
    action: Action,
    parts: &'a Parts,
    body: Body,
) -> Result<Admitted<'a>, Failure> {
    let caller = Caller::authenticate(identity, &parts.headers).await?;
    if parts.uri.query().is_some()
        || scalar_header(&parts.headers, header::CONTENT_TYPE.as_str())?
            .and_then(|value| value.split(';').next())
            .map(str::trim)
            != Some("application/json")
    {
        return Err(Failure::invalid());
    }
    let bytes = to_bytes(body, 64 * 1024)
        .await
        .map_err(|_| Failure::new(StatusCode::PAYLOAD_TOO_LARGE, "PAYLOAD_TOO_LARGE"))?;
    let StrictJson(args) = serde_json::from_slice(&bytes).map_err(|_| Failure::invalid())?;
    let mut args = args.as_object().cloned().ok_or_else(Failure::invalid)?;
    let body_command = optional_string(&mut args, "command_id")?;
    let head_command = scalar_header(&parts.headers, "checklist-command-id")?;
    let parse = |value: &str| value.parse::<CommandId>().map_err(Failure::from);
    if let (Some(head), Some(body)) = (head_command, body_command.as_deref())
        && parse(head)? != parse(body)?
    {
        return Err(Failure::invalid());
    }
    let command_wire = head_command
        .or(body_command.as_deref())
        .ok_or(Error::AdmissionRequired)?;
    let command = parse(command_wire)?;
    let body_project = optional_string(&mut args, "project_id")?;
    let project = match &action {
        Action::Reserve(project) | Action::Commit(project, _) => {
            if body_project
                .as_ref()
                .is_some_and(|declared| declared != project)
            {
                return Err(Failure::invalid());
            }
            project
        }
        _ => body_project.as_ref().ok_or_else(Failure::invalid)?,
    };
    if !identifier_valid(project) {
        return Err(Failure::invalid());
    }

    let normalized = match action {
        Action::Commit(_, upload) => {
            let body_id = optional_string(&mut args, "upload_id")?;
            if !args.is_empty()
                || body_id
                    .as_deref()
                    .is_some_and(|id| id != upload.to_string())
            {
                return Err(Failure::invalid());
            }
            json!({ "upload_id": upload })
        }
        _ => Value::Object(args),
    };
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
            command_id: command_wire,
            admission,
            signature: signature.as_ref(),
        },
        proof_digest: proof_digest.clone(),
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

struct Submission<'a> {
    caller: &'a Caller<'a>,
    identity: &'a IdentityService,
    objects: &'a Arc<Objects>,
    project: &'a str,
    intent: &'a Intent,
    args: &'a Value,
    mutation: Mutation<'a>,
    proof_digest: Option<String>,
}

async fn submit(input: Submission<'_>) -> Result<(Receipt, AgentAction), Failure> {
    let Submission {
        caller,
        identity,
        objects,
        project,
        intent,
        args,
        mutation,
        proof_digest,
    } = input;
    let Mutation {
        command_id,
        admission,
        signature,
    } = mutation;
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
    let work = Write {
        objects: objects.clone(),
        project: project.to_owned(),
        issuer: issuer.id.to_owned(),
        owner: issuer.owner,
        intent: intent.clone(),
        proof_digest,
    };
    let receipt = if issuer.owner {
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
                move |db, _| Box::pin(work.clone().apply(db)),
            )
            .await.map_err(Failure::from)
    } else {
        if signature.is_some() {
            return Err(Failure::invalid());
        }
        identity
            .submit_agent(
                caller.access,
                project,
                agent_action,
                command_id,
                admission,
                args,
                async move |db| work.clone().apply(db).await,
            )
            .await.map_err(Failure::from)
    }.map_err(|failure| {
        if failure.code == "COMMAND_ADMISSION_REQUIRED" {
            failure.with_command(command_id.to_owned(), "unknown")
        } else {
            failure
        }
    })?;
    Ok((receipt, agent_action))
}

#[cfg(test)]
#[allow(dead_code, reason = "used by the isolated 4A integration fixture")]
pub(crate) async fn admit_upload(
    identity: &IdentityService,
    objects: &Arc<Objects>,
    project: String,
    upload: Uuid,
    request: Request,
) -> Result<Receipt, String> {
    let (parts, body) = request.into_parts();
    admit(
        identity,
        objects,
        Action::Commit(project, upload),
        &parts,
        body,
    )
    .await
    .map(|admitted| admitted.receipt)
    .map_err(|failure| failure.code)
}

#[derive(Clone)]
struct Write {
    objects: Arc<Objects>,
    project: String,
    issuer: String,
    owner: bool,
    intent: Intent,
    proof_digest: Option<String>,
}

impl Write {
    async fn apply(self, db: &mut PgConnection) -> Result<TransactionWork<CommandOutcome>, Error> {
        let Self {
            objects,
            project,
            issuer,
            owner,
            intent,
            proof_digest,
        } = self;
        let issuer = Issuer {
            id: &issuer,
            owner,
            capability: intent.capability(),
            write: intent.writes(),
        };
        let project = project.as_str();
        let data = match &intent {
            Intent::Reserve(args) => objects
                .reserve(db, project, &issuer, args)
                .await
                .map(|upload| json!(upload)),
            Intent::Commit(upload, command, _) => {
                match objects
                    .check_commit(db, project, &issuer, *upload, *command)
                    .await
                {
                    Err(error) => Err(error),
                    Ok(()) => {
                        // Staging claim and copy start after the admission commits.
                        return Ok(TransactionWork::new(CommandOutcome::Queue {
                            intent: ReceiptBody::Inline(json!({
                                "upload_id": upload,
                                "proof_digest": proof_digest.ok_or(Error::AdmissionRequired)?
                            })),
                        }));
                    }
                }
            }
            Intent::Lease(args) => objects
                .lease(db, project, &issuer, args)
                .await
                .map(|lease| json!(lease)),
            Intent::Release(args) => objects
                .release_reader(db, project, &issuer, &args.read_hold_id)
                .await
                .map(|state| json!({ "read_hold_id": args.read_hold_id, "state": state })),
        };
        let terminal = match data {
            Ok(data) => Terminal::Success(ReceiptBody::Inline(data)),
            Err(ObjectsError::Store(error)) => return Err(error.into()),
            // A retryable admission whose staging transfer has not ended does not
            // consume the client's command UUID.
            Err(ObjectsError::InFlight) if matches!(intent, Intent::Commit(..)) => {
                return Err(Error::LeaseLost);
            }
            Err(error) => {
                let fault = Failure::from(error);
                Terminal::Failure {
                    code: fault.code.clone(),
                    body: Some(ReceiptBody::Inline(json!({
                        "status": fault.status.as_u16(), "details": fault.details
                    }))),
                }
            }
        };
        Ok(TransactionWork::new(CommandOutcome::Complete(terminal)))
    }
}

async fn drive_upload_commit(
    routes: &ObjectCommands,
    caller: &Caller<'_>,
    issuer: &Issuer<'_>,
    project: &str,
    operation: CommitOperation,
    proof_digest: &str,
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
        let result = routes.objects.copy(&plan).await?;
        let mut db = begin().await?;
        routes
            .objects
            .finish_commit_operation(&mut db, project, issuer, operation, result)
            .await?;
        db.commit().await.map_err(Error::from)?;
    }
    Ok(())
}

async fn project_result(
    routes: &ObjectCommands,
    caller: &Caller<'_>,
    issuer: &Issuer<'_>,
    project: &str,
    intent: &Intent,
    receipt: Receipt,
) -> Result<Value, Failure> {
    let terminal = match receipt.outcome {
        ReceiptOutcome::Terminal(terminal) => terminal,
        ReceiptOutcome::Operation(operation) => match operation.state {
            OperationState::Queued | OperationState::Running => {
                return Ok(json!({
                    "command_id": receipt.command_id, "command_outcome": "accepted",
                    "operation_id": operation.id
                }));
            }
            OperationState::Succeeded(body) => Terminal::Success(body),
            OperationState::Failed(error) => error,
            OperationState::Interrupted(interruption) => {
                use checklist_store::admission::Interruption;
                let code = match interruption {
                    Interruption::Interrupted => "OPERATION_INTERRUPTED",
                    Interruption::Restored => "OPERATION_RESTORED",
                };
                return Err(Failure::new(StatusCode::CONFLICT, code).with_command(
                    receipt.command_id,
                    if operation.outcome_unknown {
                        "unknown"
                    } else {
                        "rejected"
                    },
                ));
            }
        },
        _ => return Err(Error::Conflict.into()),
    };
    let mut data = match terminal {
        Terminal::Success(ReceiptBody::Inline(data)) => data,
        Terminal::Failure { code, body } => {
            let status = match code.as_str() {
                "NOT_FOUND" => StatusCode::NOT_FOUND,
                "REVISION_CONFLICT" => StatusCode::PRECONDITION_FAILED,
                "OBJECT_UNAVAILABLE" => StatusCode::GONE,
                _ => StatusCode::CONFLICT,
            };
            let mut failure = Failure::new(status, code);
            if let Some(ReceiptBody::Inline(body)) = body {
                failure.status = body["status"]
                    .as_u64()
                    .and_then(|status| StatusCode::from_u16(status as u16).ok())
                    .unwrap_or(status);
                failure.details = body["details"].clone();
            }
            return Err(failure.with_command(receipt.command_id, "rejected"));
        }
        _ => return Err(Error::Conflict.into()),
    };
    let projected = async {
        match intent {
            Intent::Reserve(_) => {
                let upload: Upload =
                    serde_json::from_value(data.clone()).map_err(|_| Error::Conflict)?;
                let mut db = routes.begin(caller, issuer, project).await?;
                let grant = routes
                    .objects
                    .upload_handle(&mut db, project, issuer, upload.upload_id)
                    .await?;
                db.commit().await.map_err(Error::from)?;
                append_transfer(&mut data, grant);
            }
            Intent::Lease(args) => {
                let mut lease: Lease = serde_json::from_value(data).map_err(|_| Error::Conflict)?;
                let mut db = routes.begin(caller, issuer, project).await?;
                routes
                    .objects
                    .label_legacy_lease(&mut db, project, args.representation, &mut lease)
                    .await?;
                let grant = routes
                    .objects
                    .read_handle(&mut db, project, issuer, &lease)
                    .await?;
                db.commit().await.map_err(Error::from)?;
                data = serde_json::to_value(lease).map_err(|_| Error::Conflict)?;
                let mut fields = data
                    .as_object_mut()
                    .expect("serialized lease object")
                    .remove("attachment")
                    .and_then(|value| value.as_object().cloned())
                    .ok_or(Error::Conflict)?;
                fields.extend(data.as_object().expect("serialized lease object").clone());
                data = Value::Object(fields);
                append_transfer(&mut data, grant);
            }
            Intent::Commit(..) if data["state"] != "published" => {
                return Err(Error::Conflict.into());
            }
            Intent::Commit(..) | Intent::Release(_) => (),
        }
        Ok(data)
    }
    .await;
    let data = projected.map_err(|failure: Failure| {
        Failure::new(failure.status, "RECEIPT_UNAVAILABLE")
            .with_command(receipt.command_id.clone(), "succeeded")
    })?;
    Ok(json!({ "data": data, "command_id": receipt.command_id, "command_outcome": "succeeded" }))
}

fn optional_string(args: &mut Map<String, Value>, field: &str) -> Result<Option<String>, Failure> {
    args.remove(field)
        .map(|value| {
            value
                .as_str()
                .map(str::to_owned)
                .ok_or_else(Failure::invalid)
        })
        .transpose()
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
