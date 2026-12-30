use super::{AgentAction, ReadContext, ServiceRead, audience, authorization::grants};
use checklist_object_operations::backend::Maintenance;
use checklist_store_admission::CommandId;
use checklist_store_core::{Lane, Primary};
use checklist_store_native::source_capture::ArchiveHold;
use checklist_store_projects::ReadError;
use checklist_store_review_batches::source_selections;
use checklist_store_review_mutations::review;
use review::{Archives, source_workflow};
use serde_json::Value;

#[derive(Default)]
pub struct SourceArchives {
    verified: Archives,
    holds: Vec<ArchiveHold>,
}
impl SourceArchives {
    pub fn verified(&self) -> &Archives {
        &self.verified
    }
}

pub struct SourceArchiveInput<'a> {
    pub access: &'a str,
    pub project: &'a str,
    pub method: &'a str,
    pub args: &'a Value,
    pub action: Option<AgentAction>,
    pub command: Option<CommandId>,
}

impl ServiceRead<'_> {
    pub async fn prepare_source_archives(
        &self,
        backend: Option<&Maintenance>,
        input: SourceArchiveInput<'_>,
    ) -> SourceArchives {
        prepare_source_archives(&self.0, backend, input).await
    }
    pub async fn release_source_archives(&self, archives: SourceArchives) {
        release_source_archives(self.primary, archives).await
    }
}

pub(super) async fn prepare_source_archives(
    context: &ReadContext<'_>,
    backend: Option<&Maintenance>,
    input: SourceArchiveInput<'_>,
) -> SourceArchives {
    let method = input.method;
    let Some(backend) = backend else {
        return SourceArchives::default();
    };
    if !source_workflow(method) {
        return SourceArchives::default();
    }
    let Ok(holds) = hold_selections(context, &input).await else {
        return SourceArchives::default();
    };
    let mut verified = Vec::with_capacity(holds.len());
    // The shared hold has a short lifetime. One bound covers the whole request.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(45);
    for hold in &holds {
        if tokio::time::Instant::now() >= deadline {
            break;
        }
        verified.push(hold.verify(backend, deadline).await);
    }
    SourceArchives {
        verified: verified.into(),
        holds,
    }
}

async fn hold_selections(
    context: &ReadContext<'_>,
    input: &SourceArchiveInput<'_>,
) -> Result<Vec<ArchiveHold>, ReadError> {
    let SourceArchiveInput {
        access,
        project,
        method,
        args,
        action,
        command,
    } = *input;
    let (mut db, subject) = context.scoped_snapshot(access, audience(access)?).await?;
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
        if let Some(hold) =
            review::hold_source_selection(&mut db, method, project, &task, &attempt, &capture)
                .await?
        {
            holds.push(hold);
        }
    }
    db.commit().await?;
    Ok::<_, ReadError>(holds)
}

pub(super) async fn release_source_archives(primary: &Primary, archives: SourceArchives) {
    if archives.holds.is_empty() {
        return;
    }
    let release = async {
        let (mut db, _) = primary.begin(Lane::Write).await?;
        for hold in archives.holds {
            hold.release(&mut db).await?;
        }
        db.commit().await?;
        Ok::<_, ReadError>(())
    };
    // Reader leases expire even if the request or process stops before release.
    let _ = release.await;
}
