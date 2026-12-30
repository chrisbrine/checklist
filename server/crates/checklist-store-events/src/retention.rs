use checklist_store_core::{Error, Identity, Lane, Primary};
use sqlx::PgConnection;
use time::{Date, Month};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EventMonth {
    start: Date,
    end: Date,
}

impl EventMonth {
    pub fn new(year: i32, month: Month) -> Result<Self, Error> {
        if !(1..=9998).contains(&year) {
            return Err(Error::InvalidInput);
        }
        let following_year = year + i32::from(month == Month::December);
        Ok(Self {
            start: Date::from_calendar_date(year, month, 1).map_err(|_| Error::InvalidInput)?,
            end: Date::from_calendar_date(following_year, month.next(), 1)
                .map_err(|_| Error::InvalidInput)?,
        })
    }
}

/// Produced by the trusted retention/restore verifier after proving the exact
/// month is eligible under history policy and recoverable from this backup,
/// and recording the approval under migration authority.
pub struct RetirementApproval {
    pub identity: Identity,
    pub month: EventMonth,
    pub verified_backup: Uuid,
    pub covered_head: i64,
}

fn window_months(today: Date) -> Result<[EventMonth; 4], Error> {
    let current = EventMonth::new(today.year(), today.month())?;
    let prior = current.start.previous_day().ok_or(Error::InvalidInput)?;
    let next = EventMonth::new(current.end.year(), current.end.month())?;
    Ok([
        EventMonth::new(prior.year(), prior.month())?,
        current,
        next,
        EventMonth::new(next.end.year(), next.end.month())?,
    ])
}

/// Prepare last month, current month and the next two UTC months.
pub async fn prepare_event_window(primary: &Primary) -> Result<(), Error> {
    let (mut tx, _) = primary.begin_maintenance(None).await?;
    let today =
        sqlx::query_scalar!(r#"SELECT (clock_timestamp() AT TIME ZONE 'UTC')::date AS "today!""#)
            .fetch_one(&mut *tx)
            .await?;
    for month in window_months(today)? {
        create_month(&mut tx, month).await?;
    }
    let any_default = sqlx::query_scalar!(
        r#"SELECT EXISTS (SELECT FROM checklist.events_default) AS "misplaced!""#
    )
    .fetch_one(&mut *tx)
    .await?;
    if any_default {
        return Err(Error::Fenced);
    }
    tx.commit().await?;
    Ok(())
}

/// The import verifier calls this in bounded pages of historical months.
pub async fn prepare_historical_month(primary: &Primary, month: EventMonth) -> Result<(), Error> {
    let (mut tx, _) = primary.begin_maintenance(None).await?;
    let importing = sqlx::query_scalar!(
        r#"SELECT (admission_mode = 'importing') AS "importing!" FROM checklist.installation"#
    )
    .fetch_one(&mut *tx)
    .await?;
    if !importing {
        return Err(Error::Fenced);
    }
    create_month(&mut tx, month).await?;
    tx.commit().await?;
    Ok(())
}

pub async fn retire_event_month(
    primary: &Primary,
    proof: &RetirementApproval,
) -> Result<(), Error> {
    let (mut tx, _) = primary.begin_maintenance(Some(Lane::Write)).await?;
    sqlx::query("SELECT checklist.maintain_event_partition($1, false, $2, $3, $4, $5)")
        .bind(proof.month.start)
        .bind(proof.identity.server_id)
        .bind(proof.identity.incarnation)
        .bind(proof.verified_backup)
        .bind(proof.covered_head)
        .execute(&mut *tx)
        .await
        .map_err(maintenance_error)?;
    crate::recount_event_fences(&mut tx).await?;
    tx.commit().await?;
    Ok(())
}

async fn create_month(db: &mut PgConnection, month: EventMonth) -> Result<(), Error> {
    sqlx::query("SELECT checklist.maintain_event_partition($1, true)")
        .bind(month.start)
        .execute(db)
        .await
        .map_err(maintenance_error)?;
    Ok(())
}

fn maintenance_error(error: sqlx::Error) -> Error {
    match error
        .as_database_error()
        .and_then(|error| error.code())
        .as_deref()
    {
        Some("CL001") => Error::RetentionUnproved,
        Some("55000") => Error::Fenced,
        _ => Error::from(error),
    }
}
