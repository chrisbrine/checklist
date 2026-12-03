use super::{Caller, Failure, Intent};
use checklist_domain::identity::{Permission, identifier_valid};
use checklist_object_operations::versions::{Error as ObjectsError, Issuer, Objects};
use checklist_store_admission::{
    CommandOutcome, Receipt, ReceiptBody, RemovalScope, Terminal, TransactionWork,
};
use checklist_store_core::Error;
use checklist_store_runtime::identity::{
    AgentAction, AgentCommand, IdentityService, Mutation, OwnerCommand,
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::sync::Arc;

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
        finish_write(&intent, data)
    }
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

pub(super) struct Submission<'a> {
    pub(super) caller: &'a Caller<'a>,
    pub(super) identity: &'a IdentityService,
    pub(super) objects: &'a Arc<Objects>,
    pub(super) project: &'a str,
    pub(super) intent: &'a Intent,
    pub(super) args: &'a Value,
    pub(super) mutation: Mutation<'a>,
    pub(super) proof_digest: Option<String>,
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
    let work = Write {
        objects: (*objects).clone(),
        project: (*project).to_owned(),
        issuer: issuer.id.to_owned(),
        owner: issuer.owner,
        intent: (*intent).clone(),
        proof_digest: proof_digest.clone(),
    };
    let receipt = write_receipt(&input, issuer.owner, agent_action, work)
        .await
        .map_err(|failure| {
            if failure.code == "COMMAND_ADMISSION_REQUIRED" {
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
                move |db, _| Box::pin(work.clone().apply(db)),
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
                async move |db| work.clone().apply(db).await,
            )
            .await
            .map_err(Failure::from)
    }
}
