use checklist_store_activity_service::activity::{HealthNotes, observe_activity_health};
use checklist_store_core::{Error, Lane, Primary};
use checklist_store_operations::health::{Health, due_health_targets, postpone_health};
use checklist_store_projects::ReadError;
use time::OffsetDateTime;

/// A ticket whose check failed, by its key, and the code of the failure.
#[derive(Debug, Eq, PartialEq)]
pub struct HealthFailure {
    pub ticket: String,
    pub code: &'static str,
}

/// Check the tickets that are due. A failure puts off only its own ticket.
pub async fn observe_due_health(
    primary: &Primary,
    notes: HealthNotes,
) -> Result<Vec<HealthFailure>, Error> {
    let (mut tx, _) = primary.begin(Lane::Snapshot).await?;
    let due = due_health_targets(&mut tx).await?;
    tx.commit().await?;
    let mut failures = Vec::new();
    for due in due {
        let (project, task) = (due.project.as_str(), due.task.as_str());
        let now = OffsetDateTime::now_utc();
        let observed = observe_activity_health(primary, &Health, project, task, now, notes).await;
        let code = match observed {
            Ok(_) => continue,
            Err(ReadError::Auth(error)) => error.code(),
            Err(ReadError::Rule(code, _)) => code,
        };
        let (mut tx, _) = primary.begin(Lane::Write).await?;
        postpone_health(&mut tx, project, task).await?;
        tx.commit().await?;
        failures.push(HealthFailure {
            ticket: due.key,
            code,
        });
    }
    Ok(failures)
}
