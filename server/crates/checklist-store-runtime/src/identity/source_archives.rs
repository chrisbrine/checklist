use super::{AgentCommand, ApprovalAttachment, AuthError, IdentityService, OwnerCommand, Subject};
use crate::{
    admission::{CommandOutcome, Receipt, TransactionWork},
    base::Error,
    communication::{self, ApprovalContext, Author},
    projects::ReadError,
    review::{Archives, source_workflow},
};
use checklist_store_identity_service::assembly::source_archives as storage;
use checklist_store_identity_service::assembly::source_archives::SourceArchiveInput;
use serde_json::Value;
use std::sync::Arc;

type HoldPreparation<'a> =
    std::pin::Pin<Box<dyn std::future::Future<Output = storage::SourceArchives> + Send + 'a>>;

#[derive(Default)]
pub(super) struct SourceArchives {
    pub verified: Archives,
    held: storage::SourceArchives,
}

impl IdentityService {
    pub async fn submit_worker_communication(
        &self,
        access: &str,
        command: AgentCommand<'_>,
        store: Option<Arc<crate::Store>>,
    ) -> Result<Receipt, AuthError> {
        let (method, project, args) = (command.action.method, command.project, command.args);
        let archives = if store.is_some() && source_workflow(method) {
            self.prepare_source_archives(SourceArchiveInput {
                access,
                project,
                method,
                args,
                action: Some(command.action),
                command: Some(command.mutation.command_id.parse()?),
            })
            .await
        } else {
            SourceArchives::default()
        };
        let work = WorkerCommunication {
            method,
            project: project.to_owned(),
            args: args.clone(),
            store,
            archives: archives.verified.clone(),
        };
        let result = self
            .submit_agent_communication(access, command, work, |db, work, subject, designated| {
                work.apply(db, subject, designated)
            })
            .await;
        self.release_source_archives(archives).await;
        result
    }

    pub async fn submit_owner_communication(
        &self,
        access: &str,
        command: OwnerCommand<'_>,
        store: Arc<crate::Store>,
        inspected: Option<ApprovalAttachment>,
    ) -> Result<Receipt, AuthError> {
        let project = command.project.ok_or(Error::InvalidInput)?;
        let method = command.method;
        let args = command.args;
        let archives = if method == "human_request_revise"
            || (method == "human_request_answer"
                && inspected.is_some()
                && args["partial"].as_bool() != Some(true))
        {
            self.prepare_source_archives(SourceArchiveInput {
                access,
                project,
                method,
                args,
                action: None,
                command: Some(command.command_id.parse()?),
            })
            .await
        } else {
            SourceArchives::default()
        };
        let result = submit_owner_approval_communication(
            self,
            access,
            command,
            (method.to_owned(), project.to_owned(), args.clone()),
            (store, inspected, archives.verified.clone()),
        )
        .await;
        self.release_source_archives(archives).await;
        result
    }

    pub(super) async fn prepare_source_archives(
        &self,
        input: SourceArchiveInput<'_>,
    ) -> SourceArchives {
        let context = checklist_store_identity_service::assembly::ServiceRead(
            checklist_store_identity_service::assembly::ReadContext {
                primary: &self.store.primary,
                credentials: self.credentials(),
            },
        );
        let prepare: HoldPreparation<'_> =
            Box::pin(context.prepare_source_archives(self.source_maintenance.as_deref(), input));
        let held = prepare.await;
        SourceArchives {
            verified: held.verified().clone(),
            held,
        }
    }

    pub(super) async fn release_source_archives(&self, archives: SourceArchives) {
        let context = checklist_store_identity_service::assembly::ServiceRead(
            checklist_store_identity_service::assembly::ReadContext {
                primary: &self.store.primary,
                credentials: self.credentials(),
            },
        );
        context.release_source_archives(archives.held).await;
    }
}

struct WorkerCommunication {
    method: &'static str,
    project: String,
    args: Value,
    store: Option<Arc<crate::Store>>,
    archives: Archives,
}

impl WorkerCommunication {
    fn apply<'db>(
        &'db self,
        db: &'db mut sqlx::PgConnection,
        subject: &'db Subject,
        designated: bool,
    ) -> super::CommandFuture<'db> {
        Box::pin(apply_worker_communication(self, db, subject, designated))
    }
}

async fn submit_owner_approval_communication(
    service: &IdentityService,
    access: &str,
    command: OwnerCommand<'_>,
    (method, project, args): (String, String, Value),
    (store, inspected, verified): (Arc<crate::Store>, Option<ApprovalAttachment>, Archives),
) -> Result<Receipt, AuthError> {
    service
        .submit_owner(access, command, move |db, owner| {
            let (method, project, args) = (method.clone(), project.clone(), args.clone());
            let (store, inspected, verified) = (store.clone(), inspected.clone(), verified.clone());
            Box::pin(async move {
                let approval = ApprovalContext {
                    store: &store,
                    inspected: inspected.as_ref().map(ApprovalAttachment::inspected),
                    archives: verified,
                };
                communication::apply_with_approval(
                    db,
                    &method,
                    &project,
                    &args,
                    Author::Owner(&owner),
                    Some(&approval),
                )
                .await
            })
        })
        .await
}

async fn apply_worker_communication(
    work: &WorkerCommunication,
    db: &mut sqlx::PgConnection,
    subject: &Subject,
    designated: bool,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    let archives = work.archives.clone();
    let author = if designated {
        Author::DesignatedWorker(subject)
    } else {
        Author::Worker(subject.issuer_id())
    };
    let Some(store) = &work.store else {
        return communication::apply(db, work.method, &work.project, &work.args, author).await;
    };
    let approval = ApprovalContext {
        store,
        inspected: None,
        archives,
    };
    let mut result = communication::apply_with_approval(
        db,
        work.method,
        &work.project,
        &work.args,
        author,
        Some(&approval),
    )
    .await?;
    reconcile_worker_reply(
        db,
        work.method,
        &work.project,
        &work.args,
        subject,
        &mut result,
    )
    .await?;
    Ok(result)
}

async fn reconcile_worker_reply(
    db: &mut sqlx::PgConnection,
    method: &str,
    project: &str,
    args: &Value,
    subject: &Subject,
    result: &mut TransactionWork<CommandOutcome>,
) -> Result<(), Error> {
    if method == "message_send"
        && args["reply_to"].is_string()
        && let Some((task, message)) = result
            .events
            .iter()
            .find(|event| event.kind == "message_saved")
            .and_then(|event| {
                event.payload["task_id"]
                    .as_str()
                    .zip(event.entity_id.as_deref())
            })
    {
        match crate::activity::reconcile_health_reply(
            db,
            &crate::production::Health,
            subject,
            project,
            task,
            message,
        )
        .await
        {
            Ok(Some(health)) => {
                result.events.extend(health.events);
                result.wake_jobs |= health.wake_jobs;
            }
            Ok(None) | Err(ReadError::Rule(..)) => (),
            Err(ReadError::Auth(error)) => return Err(error.into()),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn source_archive_preparation_uses_review_hold_selection() {
        // The database case separately exercises the stale member's savepoint.
        let preparation = include_str!(
            "../../../checklist-store-identity-service/src/assembly/source_archives.rs"
        )
        .split_once("pub(super) async fn prepare_source_archives(")
        .unwrap()
        .1
        .split_once("pub(super) async fn release_source_archives(")
        .unwrap()
        .0;
        assert!(preparation.contains("review::hold_source_selection("));
        assert!(!preparation.contains("hold_record("));
    }
}
