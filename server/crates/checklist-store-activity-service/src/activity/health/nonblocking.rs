use super::observation::run_observation;
use super::*;
use checklist_store_core::{AuthError, try_lock_project_work};

/// Non-blocking trusted observation for the background maintenance loop.
/// Returns at once when admission, the project fence, or the ticket row is locked.
pub async fn try_observe_activity_health(
    primary: &Primary,
    lookup: &impl HealthLookup,
    project: &str,
    task: &str,
    observed_at: OffsetDateTime,
    notes: HealthNotes,
) -> Result<HealthObservation, ReadError> {
    let (mut tx, _) = match primary.begin_with(Lane::Write, false).await {
        Ok(started) => started,
        Err(error) if is_lock_unavailable(&error) => return Ok(HealthObservation::AdmissionLocked),
        Err(error) => return Err(error.into()),
    };
    let selected = match lock_observation_target(&mut tx, project, task).await? {
        Ok(selected) => selected,
        Err(locked) => return Ok(locked),
    };
    let observation = Observation {
        project,
        task,
        at: observed_at.unix_timestamp(),
        incarnation: primary.identity().incarnation,
        notes,
    };
    match run_observation(tx, lookup, observation, &selected).await {
        Ok(changed) => Ok(HealthObservation::Observed(changed)),
        Err(error) if read_lock_unavailable(&error) => Ok(HealthObservation::TicketLocked),
        Err(error) => Err(error),
    }
}

async fn lock_observation_target(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<Result<Ticket, HealthObservation>, Error> {
    sqlx::query("SET LOCAL lock_timeout = '50ms'")
        .execute(&mut *db)
        .await?;
    match try_lock_project_work(&mut *db, project).await {
        Ok(true) => {}
        Ok(false) => return Ok(Err(HealthObservation::ProjectLocked)),
        Err(error) if is_lock_unavailable(&error) => {
            return Ok(Err(HealthObservation::ProjectLocked));
        }
        Err(error) => return Err(error),
    }
    match ticket_nowait(db, project, task).await {
        Ok(selected) => Ok(Ok(selected)),
        Err(error) if is_lock_unavailable(&error) => Ok(Err(HealthObservation::TicketLocked)),
        Err(error) => Err(error),
    }
}

async fn ticket_nowait(db: &mut PgConnection, project: &str, id: &str) -> Result<Ticket, Error> {
    if !identifier_valid(project) || !identifier_valid(id) {
        return Err(Error::InvalidInput);
    }
    sqlx::query_as(sqlx::AssertSqlSafe(ticket_sql::ticket_nowait_sql()))
        .bind(project)
        .bind(id)
        .fetch_optional(db)
        .await?
        .ok_or(Error::NotFound)
}

fn is_lock_unavailable(error: &Error) -> bool {
    error.sqlstate() == Some("55P03")
}

fn read_lock_unavailable(error: &ReadError) -> bool {
    matches!(error, ReadError::Auth(AuthError::Store(e)) if is_lock_unavailable(e))
}
