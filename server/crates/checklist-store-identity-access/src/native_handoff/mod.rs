//! Codex handoff receipts and worker-owned context attachment.

mod observation;

pub use checklist_store_native::handoff::observation::{Observation, StartOutcome};

use crate::{AgentAction, AgentCommand, AuthError, IdentityService, Mutation, OwnerCommand};
use checklist_domain::identity::{Audience, Permission, identifier_valid};
use checklist_store_admission::{CommandId, Receipt, RemovalScope};
use checklist_store_core::Error;
pub use checklist_store_native::handoff::project_ticket;
use checklist_store_native::handoff::{self, Prepare, SessionBinding, check_scope};
use serde::Deserialize;
use serde_json::Value;

pub use checklist_store_native_service::native_handoff::{ATTACH, PREPARE, START, WORKER_COMMANDS};
pub fn agent_action(method: &str) -> Option<AgentAction> {
    let method = WORKER_COMMANDS
        .iter()
        .copied()
        .find(|name| *name == method)?;
    Some(AgentAction {
        method,
        capability: method,
        role: "worker",
        permission: Permission::Write,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Task {
    task_id: String,
}

impl IdentityService {
    pub async fn native_handoff_worker(
        &self,
        access: &str,
        project: &str,
        method: &str,
        args: &Value,
        mutation: Mutation<'_>,
    ) -> Result<Receipt, AuthError> {
        let action = agent_action(method).ok_or(Error::InvalidInput)?;
        let input: Task = serde_json::from_value(args.clone()).map_err(|_| Error::InvalidInput)?;
        check_scope(project, &input.task_id)?;
        if mutation.signature.is_some() {
            return Err(Error::InvalidInput.into());
        }
        let subject = self.authenticate(access, Audience::Agent).await?;
        Ok(self
            .submit_agent_boxed(
                access,
                AgentCommand {
                    project,
                    action,
                    mutation,
                    args,
                },
                (project.to_owned(), input.task_id, subject),
                move |db, (project, task, subject)| {
                    Box::pin(async move {
                        let task = match resolve_handoff_task(db, &project, &task).await? {
                            Ok(task) => task,
                            Err(failure) => return Ok(failure),
                        };
                        handoff::apply_worker(
                            db,
                            project,
                            &task,
                            action.method == START,
                            SessionBinding {
                                session: subject.issuer_id(),
                                generation: subject.generation(),
                            },
                        )
                        .await
                    })
                },
            )
            .await?)
    }

    pub async fn native_handoff_prepare(
        &self,
        access: &str,
        project: &str,
        args: &Value,
        mutation: Mutation<'_>,
    ) -> Result<Receipt, AuthError> {
        let input: Prepare =
            serde_json::from_value(args.clone()).map_err(|_| Error::InvalidInput)?;
        check_scope(project, &input.task_id)?;
        if input.provider != "codex"
            || input.expected_revision < 1
            || !identifier_valid(&input.attempt_id)
        {
            return Err(Error::InvalidInput.into());
        }
        let id = mutation.command_id.parse::<CommandId>()?.as_uuid();
        let command = OwnerCommand {
            method: PREPARE,
            project: Some(project),
            command_id: mutation.command_id,
            admission: mutation.admission,
            signature: mutation.signature,
            args,
            legacy_digest: None,
            removal_scope: RemovalScope::Project,
            removes_content: false,
        };
        let project_id = project.to_owned();
        self.submit_owner_with_work_fence(access, command, true, move |db, owner| {
            let mut input = input.clone();
            let project = project_id.clone();
            Box::pin(async move {
                input.task_id = match resolve_handoff_task(db, &project, &input.task_id).await? {
                    Ok(task) => task,
                    Err(failure) => return Ok(failure),
                };
                handoff::apply_prepare(db, &project, input, id, owner.principal()).await
            })
        })
        .await
    }
}

async fn resolve_handoff_task(
    db: &mut sqlx::PgConnection,
    project: &str,
    raw: &str,
) -> Result<
    Result<String, checklist_store_admission::TransactionWork<checklist_store_admission::CommandOutcome>>,
    Error,
> {
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT id FROM checklist.tickets WHERE project_id=$1 AND (id=$2 OR key=$2) ORDER BY (id=$2) DESC LIMIT 2",
    )
    .bind(project)
    .bind(raw)
    .fetch_all(db)
    .await?;
    let code = if rows.is_empty() {
        Some("NOT_FOUND")
    } else if rows.len() > 1 && rows[0] != raw {
        Some("CONFLICT")
    } else {
        None
    };
    if let Some(code) = code {
        return Ok(Err(checklist_store_admission::TransactionWork::new(
            checklist_store_admission::CommandOutcome::Complete(
                checklist_store_admission::Terminal::Failure {
                    code: code.into(),
                    body: Some(checklist_store_admission::ReceiptBody::Inline(
                        serde_json::json!({"field": "task_id"}),
                    )),
                },
            ),
        )));
    }
    Ok(Ok(rows[0].clone()))
}
