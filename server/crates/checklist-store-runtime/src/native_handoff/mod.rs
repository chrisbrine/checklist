//! Codex handoff receipts and worker-owned context attachment.

mod observation;

pub use checklist_store_native::handoff::observation::{Observation, StartOutcome};

use crate::{
    Error,
    admission::{Receipt, RemovalScope},
    identity::{AgentAction, AgentCommand, AuthError, IdentityService, Mutation, OwnerCommand},
};
use checklist_domain::identity::{Audience, Permission, identifier_valid};
pub use checklist_store_native::handoff::project_ticket;
use checklist_store_native::handoff::{self, Prepare, SessionBinding, check_scope};
use serde::Deserialize;
use serde_json::Value;

pub const START: &str = "codex_thread_start";
pub const ATTACH: &str = "session_attach_task";
pub const PREPARE: &str = "task_handoff_prepare";
pub const WORKER_COMMANDS: &[&str] = &[START, ATTACH];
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
                        handoff::apply_worker(
                            db,
                            project,
                            task,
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
        let id = mutation
            .command_id
            .parse::<crate::admission::CommandId>()?
            .as_uuid();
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
            let input = input.clone();
            let project = project_id.clone();
            Box::pin(async move {
                handoff::apply_prepare(db, &project, input, id, owner.principal()).await
            })
        })
        .await
    }
}
