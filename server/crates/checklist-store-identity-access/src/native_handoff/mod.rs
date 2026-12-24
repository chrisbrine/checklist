//! Codex handoff receipts and worker-owned context attachment.

mod observation;

pub use checklist_store_native::handoff::observation::{Observation, StartOutcome};

use crate::{AgentAction, AgentCommand, AuthError, IdentityService, Mutation, OwnerCommand};
use checklist_domain::identity::{Audience, Permission, identifier_valid};
use checklist_store_admission::{CommandId, Receipt, RemovalScope};
use checklist_store_core::Error;
use checklist_store_native::handoff::{self, Prepare, SessionBinding, resolve_handoff_task};
pub use checklist_store_native::handoff::{project_checkpoint, project_ticket};
use serde::Deserialize;
use serde_json::Value;

pub use checklist_store_native_service::{impact::preview_impact, native_handoff::{ATTACH, PREPARE, START, WORKER_COMMANDS}};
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
    expected_revision: Option<i64>,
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
        if !identifier_valid(project) {
            return Err(Error::InvalidInput.into());
        }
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
                (project.to_owned(), input, subject),
                move |db, (project, task, subject)| {
                    Box::pin(apply_resolved_worker(
                        db,
                        project,
                        task,
                        subject,
                        action.method == START,
                    ))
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
        if !identifier_valid(project) {
            return Err(Error::InvalidInput.into());
        }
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

async fn apply_resolved_worker(
    db: &mut sqlx::PgConnection,
    project: &str,
    input: &Task,
    subject: &crate::Subject,
    start: bool,
) -> Result<
    checklist_store_admission::TransactionWork<checklist_store_admission::CommandOutcome>,
    Error,
> {
    let task = match resolve_handoff_task(db, project, &input.task_id).await? {
        Ok(task) => task,
        Err(failure) => return Ok(failure),
    };
    let binding = SessionBinding {
        session: subject.issuer_id(),
        generation: subject.generation(),
    };
    handoff::apply_worker(db, project, &task, start, binding, input.expected_revision).await
}
