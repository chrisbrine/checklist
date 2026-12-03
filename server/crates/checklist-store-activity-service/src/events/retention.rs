use checklist_store_core::{Error, Identity, Lane, Primary};
use sqlx::{AssertSqlSafe, PgConnection};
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

    fn table(self) -> String {
        format!(
            "checklist.events_{:04}_{:02}",
            self.start.year(),
            u8::from(self.start.month())
        )
    }

    fn postgres_bound(self) -> String {
        format!(
            "FOR VALUES FROM ('{} 00:00:00+00') TO ('{} 00:00:00+00')",
            self.start, self.end
        )
    }
}

/// Produced by the trusted retention/restore verifier after proving the exact
/// month is eligible under history policy and recoverable from this backup.
pub struct RetirementApproval {
    pub identity: Identity,
    pub month: EventMonth,
    pub verified_backup: Uuid,
    pub covered_head: i64,
}

/// Prepare last month, current month and the next two UTC months.
pub async fn prepare_event_window(primary: &Primary) -> Result<(), Error> {
    let (mut tx, _) = primary.begin_maintenance(None).await?;
    let today =
        sqlx::query_scalar!(r#"SELECT (clock_timestamp() AT TIME ZONE 'UTC')::date AS "today!""#)
            .fetch_one(&mut *tx)
            .await?;
    let current = EventMonth::new(today.year(), today.month())?;
    let prior = current.start.previous_day().ok_or(Error::InvalidInput)?;
    let next = EventMonth::new(current.end.year(), current.end.month())?;
    for month in [
        EventMonth::new(prior.year(), prior.month())?,
        current,
        next,
        EventMonth::new(next.end.year(), next.end.month())?,
    ] {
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
    if proof.identity != primary.identity() {
        return Err(Error::RetentionUnproved);
    }
    let (mut tx, _) = primary.begin_maintenance(Some(Lane::Write)).await?;
    let start = proof.month.start.midnight().assume_utc();
    let end = proof.month.end.midnight().assume_utc();
    let backup_head = verified_backup_head(&mut tx, proof, end).await?;
    if !verify_month(&mut tx, proof.month).await? {
        // An absent partition can be an idempotent retirement retry.
        tx.commit().await?;
        return Ok(());
    }
    let current = super::window(&mut tx).await?;
    let retired_head = sqlx::query_scalar!(
        r#"SELECT MAX(seq) AS "max?"
               FROM checklist.events WHERE occurred_at >= $1 AND occurred_at < $2"#,
        start,
        end
    )
    .fetch_one(&mut *tx)
    .await?;
    let Some(retired_head) = retired_head else {
        // Empty or already retired. Claims of backup coverage were
        // verified, and there is no window change to publish.
        drop_month(&mut tx, proof.month).await?;
        tx.commit().await?;
        return Ok(());
    };
    finish_retirement(
        &mut tx,
        proof,
        RetirementWindow {
            start,
            end,
            retired_head,
            backup_head,
            current,
        },
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn create_month(db: &mut PgConnection, month: EventMonth) -> Result<(), Error> {
    // The DDL interpolation uses only validated UTC calendar dates and a
    // table name derived from their numeric year/month components.
    let start = month.start.midnight().assume_utc();
    let end = month.end.midnight().assume_utc();
    let table = month.table();
    sqlx::raw_sql(AssertSqlSafe(format!(
        "CREATE TABLE IF NOT EXISTS {table} PARTITION OF checklist.events
         FOR VALUES FROM ('{start}') TO ('{end}')"
    )))
    .execute(&mut *db)
    .await?;
    if !verify_month(db, month).await? {
        return Err(Error::Fenced);
    }
    Ok(())
}

async fn verify_month(db: &mut PgConnection, month: EventMonth) -> Result<bool, Error> {
    let catalog = sqlx::query!(
        r#"SELECT pg_get_expr(c.relpartbound, c.oid) AS "bounds?",
                  EXISTS (
                      SELECT FROM pg_catalog.pg_inherits i
                      WHERE i.inhrelid = c.oid AND i.inhparent = 'checklist.events'::regclass
                  ) AS "attached!"
           FROM pg_catalog.pg_class c WHERE c.oid = to_regclass($1)"#,
        month.table()
    )
    .fetch_optional(db)
    .await?;
    match catalog {
        None => Ok(false),
        Some(row) if row.attached && row.bounds.as_deref() == Some(&month.postgres_bound()) => {
            Ok(true)
        }
        Some(_) => Err(Error::Fenced),
    }
}

async fn drop_month(db: &mut PgConnection, month: EventMonth) -> Result<(), Error> {
    sqlx::raw_sql(AssertSqlSafe(format!(
        "DROP TABLE IF EXISTS {}",
        month.table()
    )))
    .execute(db)
    .await?;
    Ok(())
}

async fn verified_backup_head(
    db: &mut PgConnection,
    proof: &RetirementApproval,
    end: time::OffsetDateTime,
) -> Result<i64, Error> {
    let age_ok = sqlx::query_scalar!(
        r#"SELECT ($1::timestamptz <= clock_timestamp() - interval '48 hours') AS "old!""#,
        end
    )
    .fetch_one(&mut *db)
    .await?;
    if !age_ok {
        return Err(Error::RetentionUnproved);
    }
    let backup_head = sqlx::query_scalar!(
        "SELECT applied_event_head FROM checklist.backup_generations
             WHERE id = $1 AND state = 'complete' AND verified_at IS NOT NULL FOR SHARE",
        proof.verified_backup.to_string()
    )
    .fetch_optional(&mut *db)
    .await?
    .flatten()
    .ok_or(Error::RetentionUnproved)?;
    Ok(backup_head)
}

struct RetirementWindow {
    start: time::OffsetDateTime,
    end: time::OffsetDateTime,
    retired_head: i64,
    backup_head: i64,
    current: super::Window,
}
async fn finish_retirement(
    db: &mut PgConnection,
    proof: &RetirementApproval,
    window: RetirementWindow,
) -> Result<(), Error> {
    let RetirementWindow {
        start,
        end,
        retired_head,
        backup_head,
        current,
    } = window;
    if retired_head > proof.covered_head
        || retired_head > backup_head
        || retired_head > current.head
    {
        return Err(Error::RetentionUnproved);
    }
    let surviving = sqlx::query_scalar!(
        r#"SELECT MIN(seq) AS "min?" FROM checklist.events
               WHERE seq > $1 AND seq <= $2 AND (occurred_at < $3 OR occurred_at >= $4)"#,
        current.floor,
        retired_head,
        start,
        end
    )
    .fetch_one(&mut *db)
    .await?;
    let next_floor = surviving
        .map_or(retired_head, |first| first - 1)
        .max(current.floor);
    drop_month(db, proof.month).await?;
    sqlx::query!(
        "UPDATE checklist.installation SET event_floor = $1,
                 event_window_epoch = event_window_epoch + CASE WHEN $2 THEN 1 ELSE 0 END",
        next_floor,
        surviving.is_some()
    )
    .execute(&mut *db)
    .await?;
    sqlx::query!("SELECT pg_notify('checklist_changes', '')")
        .execute(&mut *db)
        .await?;
    Ok(())
}
