use checklist_store_activity_service::activity::{
    HealthNotes, HealthObservation, try_observe_activity_health,
};
use checklist_store_core::{Error, Lane, Primary};
use checklist_store_operations::health::{DueHealth, Health, due_health_targets, postpone_health};
use checklist_store_projects::ReadError;
use std::collections::HashSet;
use std::ops::ControlFlow;
use std::time::{Duration, Instant};
use time::OffsetDateTime;

/// Bound how long one maintenance turn can hold the shared worker loop.
const TURN_BUDGET: Duration = Duration::from_secs(2);

/// A ticket whose check failed, by its key, and the code of the failure.
#[derive(Debug, Eq, PartialEq)]
pub struct HealthFailure {
    pub ticket: String,
    pub code: &'static str,
}

fn is_lock_unavailable(error: &Error) -> bool {
    error.sqlstate() == Some("55P03")
}

type BoxFuture<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

/// Check the tickets that are due. Locked projects and rows are skipped without
/// waiting; a non-lock failure puts off only its own ticket.
pub fn observe_due_health<'a>(
    primary: &'a Primary,
    notes: HealthNotes,
) -> impl std::future::Future<Output = Result<Vec<HealthFailure>, Error>> + Send + 'a {
    let fut: BoxFuture<'a, _> = Box::pin(observe_due_health_inner(primary, notes));
    fut
}

async fn observe_due_health_inner(
    primary: &Primary,
    notes: HealthNotes,
) -> Result<Vec<HealthFailure>, Error> {
    let started = Instant::now();
    let Some(due) = select_due_targets(primary).await? else {
        return Ok(Vec::new());
    };
    let mut failures = Vec::new();
    let mut locked_projects = HashSet::new();
    for item in due {
        if started.elapsed() >= TURN_BUDGET {
            break;
        }
        if observe_one(primary, notes, item, &mut locked_projects, &mut failures)
            .await?
            .is_break()
        {
            break;
        }
    }
    Ok(failures)
}

async fn select_due_targets(primary: &Primary) -> Result<Option<Vec<DueHealth>>, Error> {
    let (mut tx, _) = match primary.begin_with(Lane::Write, false).await {
        Ok(started) => started,
        Err(error) if is_lock_unavailable(&error) => return Ok(None),
        Err(error) => return Err(error),
    };
    let due = due_health_targets(&mut tx).await?;
    tx.commit().await?;
    Ok(Some(due))
}

async fn observe_one(
    primary: &Primary,
    notes: HealthNotes,
    due: DueHealth,
    locked_projects: &mut HashSet<String>,
    failures: &mut Vec<HealthFailure>,
) -> Result<ControlFlow<()>, Error> {
    if locked_projects.contains(&due.project) {
        return Ok(ControlFlow::Continue(()));
    }
    let (project, task) = (due.project.as_str(), due.task.as_str());
    let now = OffsetDateTime::now_utc();
    match try_observe_activity_health(primary, &Health, project, task, now, notes).await {
        Ok(HealthObservation::Observed(_) | HealthObservation::TicketLocked) => {}
        Ok(HealthObservation::AdmissionLocked) => return Ok(ControlFlow::Break(())),
        Ok(HealthObservation::ProjectLocked) => {
            locked_projects.insert(due.project);
        }
        Err(error) => {
            postpone_failure(primary, project, task).await?;
            failures.push(HealthFailure {
                ticket: due.key,
                code: failure_code(&error),
            });
        }
    }
    Ok(ControlFlow::Continue(()))
}

fn failure_code(error: &ReadError) -> &'static str {
    match error {
        ReadError::Auth(error) => error.code(),
        ReadError::Rule(code, _) => code,
    }
}

async fn postpone_failure(primary: &Primary, project: &str, task: &str) -> Result<(), Error> {
    let (mut tx, _) = match primary.begin_with(Lane::Write, false).await {
        Ok(started) => started,
        Err(error) if is_lock_unavailable(&error) => return Ok(()),
        Err(error) => return Err(error),
    };
    sqlx::query("SET LOCAL lock_timeout = '50ms'")
        .execute(&mut *tx)
        .await?;
    match postpone_health(&mut tx, project, task).await {
        Ok(()) => tx.commit().await.map_err(Error::from),
        Err(error) if is_lock_unavailable(&error) => Ok(()),
        Err(error) => Err(error),
    }
}
