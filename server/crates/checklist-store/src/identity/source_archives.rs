use super::{
    AgentAction, AgentCommand, ApprovalAttachment, AuthError, IdentityService, OwnerCommand,
    assembly::{audience, grants},
};
use crate::{
    admission::{CommandId, Receipt},
    base::{Error, Lane},
    communication::{self, ApprovalContext, Author},
    projects::ReadError,
    review::{Archives, source_selections, source_workflow},
    source_capture::ArchiveHold,
};
use serde_json::Value;
use std::sync::Arc;

#[derive(Default)]
pub(super) struct SourceArchives {
    pub verified: Archives,
    holds: Vec<ArchiveHold>,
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
            self.prepare_source_archives(access, project, method, args, Some(command.action),
                Some(command.mutation.command_id.parse()?)).await
        } else {
            SourceArchives::default()
        };
        let verified = archives.verified.clone();
        let result = self.submit_agent_communication(
            access, command, (project.to_owned(), args.clone(), store),
            move |db, (project, args, store), subject, designated| {
                let archives = verified.clone();
                Box::pin(async move {
                    let author = if designated { Author::DesignatedWorker(subject) }
                        else { Author::Worker(subject.issuer_id()) };
                    let Some(store) = store else {
                        return communication::apply(db, method, project, args, author).await;
                    };
                    let approval = ApprovalContext { store, inspected: None, archives };
                    let mut result = communication::apply_with_approval(
                        db, method, project, args, author, Some(&approval),
                    ).await?;
                    if method == "message_send" && args["reply_to"].is_string()
                        && let Some((task, message)) = result.events.iter()
                            .find(|event| event.kind == "message_saved")
                            .and_then(|event| event.payload["task_id"].as_str().zip(event.entity_id.as_deref()))
                    {
                        match crate::activity::reconcile_health_reply(db, &crate::production::Health,
                            subject, project, task, message).await
                        {
                            Ok(Some(health)) => {
                                result.events.extend(health.events);
                                result.wake_jobs |= health.wake_jobs;
                            }
                            Ok(None) | Err(ReadError::Rule(..)) => (),
                            Err(ReadError::Auth(error)) => return Err(error.into()),
                        }
                    }
                    Ok(result)
                })
            },
        ).await;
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
            self.prepare_source_archives(
                access,
                project,
                method,
                args,
                None,
                Some(command.command_id.parse()?),
            )
            .await
        } else {
            SourceArchives::default()
        };
        let (method, project, args) = (method.to_owned(), project.to_owned(), args.clone());
        let verified = archives.verified.clone();
        let result = self
            .submit_owner(access, command, move |db, owner| {
                let (method, project, args) = (method.clone(), project.clone(), args.clone());
                let (store, inspected, verified) =
                    (store.clone(), inspected.clone(), verified.clone());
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
            .await;
        self.release_source_archives(archives).await;
        result
    }

    pub(super) async fn prepare_source_archives(
        &self,
        access: &str,
        project: &str,
        method: &str,
        args: &Value,
        action: Option<AgentAction>,
        command: Option<CommandId>,
    ) -> SourceArchives {
        let Some(backend) = &self.source_maintenance else {
            return SourceArchives::default();
        };
        if !source_workflow(method) {
            return SourceArchives::default();
        }
        let prepare = async {
            let (mut db, subject) = self.scoped_snapshot(access, audience(access)?).await?;
            grants(&mut db, &subject, Some(project), action).await?;
            if let Some(command) = command {
                let completed: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT FROM checklist.commands WHERE principal=$1 AND command_id=$2
                      AND project_id=$3 AND method=$4 AND state IN ('succeeded','failed','expired'))",
                ).bind(&subject.principal).bind(command.to_string()).bind(project).bind(method)
                    .fetch_one(&mut *db).await?;
                if completed {
                    return Ok(Vec::new());
                }
            }
            let selected = source_selections(&mut db, project, method, args).await?;
            let mut holds = Vec::new();
            for (task, attempt, capture) in selected {
                if let Some(hold) = crate::review::hold_source_selection(
                    &mut db, method, project, &task, &attempt, &capture,
                )
                .await?
                {
                    holds.push(hold);
                }
            }
            db.commit().await?;
            Ok::<_, ReadError>(holds)
        };
        let Ok(holds) = prepare.await else {
            return SourceArchives::default();
        };
        let mut verified = Vec::with_capacity(holds.len());
        // The shared hold has a short lifetime. One bound covers the whole request.
        let _ = tokio::time::timeout(std::time::Duration::from_secs(45), async {
            for hold in &holds {
                if let Ok(proof) = hold.verify(backend).await {
                    verified.push(proof);
                }
            }
        })
        .await;
        SourceArchives {
            verified: verified.into(),
            holds,
        }
    }

    pub(super) async fn release_source_archives(&self, archives: SourceArchives) {
        if archives.holds.is_empty() {
            return;
        }
        let release = async {
            let (mut db, _) = self.store.begin(Lane::Write).await?;
            for hold in archives.holds {
                hold.release(&mut db).await?;
            }
            db.commit().await?;
            Ok::<_, ReadError>(())
        };
        // Reader leases expire even if the request or process stops before release.
        let _ = release.await;
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn source_archive_preparation_uses_review_hold_selection() {
        // The database case separately exercises the stale member's savepoint.
        let preparation = include_str!("source_archives.rs")
            .split_once("pub(super) async fn prepare_source_archives(")
            .unwrap()
            .1
            .split_once("pub(super) async fn release_source_archives(")
            .unwrap()
            .0;
        assert!(preparation.contains("crate::review::hold_source_selection("));
        assert!(!preparation.contains("hold_record("));
    }
}
