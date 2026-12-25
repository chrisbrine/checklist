//! Service-started full-store backups. The API server admits one ordinary
//! `backup_create` operation when the newest verified generation is older
//! than the configured interval. The private recovery worker runs it.

use checklist_store_admission::{
    Access, AdmissionStore, Authorize, Caller, Command, CommandDigest, CommandOutcome, ReceiptBody,
    ReceiptOutcome, RemovalScope, Scope, TransactionWork,
};
use checklist_store_core::{Error, Lane, Primary};
use serde_json::json;
use sqlx::PgConnection;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use uuid::Uuid;

/// The only principal that the private worker runs as a setup caller.
pub const SERVICE_BACKUP_PRINCIPAL: &str = "service:backup-schedule";
const METHOD: &str = "backup_create";
/// A refused, failed or interrupted service attempt waits this long for
/// intervals over one hour, and 15 minutes for hourly schedules.
const SERVICE_BACKUP_RETRY: Duration = Duration::from_secs(60 * 60);
const SERVICE_BACKUP_HOURLY_RETRY: Duration = Duration::from_secs(15 * 60);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BackupSchedule {
    pub interval: Duration,
}

impl BackupSchedule {
    /// Accept 1 to 168 hours. Retries need a shorter wait than the interval.
    pub fn every_hours(hours: u16) -> Option<Self> {
        (1..=168).contains(&hours).then(|| Self {
            interval: Duration::from_secs(u64::from(hours) * 60 * 60),
        })
    }

    /// Retry wait after a refused, failed or interrupted service backup attempt.
    pub fn retry_wait(self) -> Duration {
        if self.interval <= Duration::from_secs(60 * 60) {
            SERVICE_BACKUP_HOURLY_RETRY
        } else {
            SERVICE_BACKUP_RETRY
        }
    }
}

/// The last attempt this schedule admitted, and its terminal failure if any.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Attempt {
    operation: Uuid,
    age: Duration,
    failure: Option<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct ScheduleFacts {
    /// Age of the newest complete verified generation, from capture start.
    newest: Option<Duration>,
    /// Any owner, agent or service `backup_create` is queued or running.
    active: bool,
    last: Option<Attempt>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum Decision {
    Wait,
    Start {
        after_failure: Option<(Uuid, String)>,
    },
}

/// Start when the newest verified backup is at least one interval old, no
/// backup runs, and the last service attempt is at least one retry wait old.
fn decide(facts: &ScheduleFacts, schedule: BackupSchedule) -> Decision {
    if facts.active || facts.newest.is_some_and(|age| age < schedule.interval) {
        return Decision::Wait;
    }
    match &facts.last {
        Some(last) if last.age < schedule.retry_wait() => Decision::Wait,
        last => Decision::Start {
            after_failure: last
                .as_ref()
                .and_then(|attempt| Some((attempt.operation, attempt.failure.clone()?))),
        },
    }
}

#[derive(Debug, Eq, PartialEq)]
pub struct Started {
    pub operation: Uuid,
    /// The earlier service attempt and its failure code, when it failed.
    pub after_failure: Option<(Uuid, String)>,
}

type BoxFuture<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

/// One schedule check. Returns the admitted operation, if one started.
pub fn service_backup_turn<'a>(
    primary: &'a Primary,
    admission: &'a AdmissionStore,
    schedule: BackupSchedule,
) -> impl std::future::Future<Output = Result<Option<Started>, Error>> + Send + 'a {
    let fut: BoxFuture<'a, _> = Box::pin(service_backup_turn_inner(primary, admission, schedule));
    fut
}

async fn service_backup_turn_inner(
    primary: &Primary,
    admission: &AdmissionStore,
    schedule: BackupSchedule,
) -> Result<Option<Started>, Error> {
    let (mut tx, installation) = primary.begin(Lane::Read).await?;
    if !installation.writable {
        tx.commit().await?;
        return Ok(None);
    }
    let facts = read_facts(&mut tx, schedule).await?;
    tx.commit().await?;
    let Decision::Start { after_failure } = decide(&facts, schedule) else {
        return Ok(None);
    };
    let Some(operation) = admit(admission, installation.authority_epoch).await? else {
        return Ok(None);
    };
    Ok(Some(Started {
        operation,
        after_failure,
    }))
}

async fn read_facts(
    db: &mut PgConnection,
    schedule: BackupSchedule,
) -> Result<ScheduleFacts, Error> {
    let newest: Option<i64> = sqlx::query_scalar(
        "SELECT floor(extract(epoch FROM clock_timestamp() - max(created_at)))::bigint
         FROM checklist.backup_generations WHERE state = 'complete' AND verified_at IS NOT NULL",
    )
    .fetch_one(&mut *db)
    .await?;
    let newest = newest.map(seconds);
    if newest.is_some_and(|age| age < schedule.interval) {
        return Ok(ScheduleFacts {
            newest,
            ..ScheduleFacts::default()
        });
    }
    Ok(ScheduleFacts {
        newest,
        active: backup_active(db).await?,
        last: last_attempt(db).await?,
    })
}

/// Any owner, agent or service `backup_create` is queued or running.
async fn backup_active(db: &mut PgConnection) -> Result<bool, Error> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.operations
                       WHERE method = $1 AND state IN ('queued','running'))",
    )
    .bind(METHOD)
    .fetch_one(db)
    .await?)
}

async fn last_attempt(db: &mut PgConnection) -> Result<Option<Attempt>, Error> {
    let row: Option<(Uuid, i64, Option<String>)> = sqlx::query_as(
        "SELECT o.id, floor(extract(epoch FROM clock_timestamp() - o.created_at))::bigint,
                CASE WHEN o.state = 'failed'
                     THEN coalesce(e.outcome_code, o.interruption_code, 'failed') END
         FROM checklist.operations o
         JOIN checklist.internal_receipts r
           ON r.id = 'operation-authority:' || o.id::text AND r.family = 'operation_authority'
          AND r.details#>>'{identity,kind}' = 'setup'
         LEFT JOIN checklist.commands e
           ON (e.principal, e.command_id) = (o.principal, o.error_command_id)
         WHERE o.principal = $1 AND o.method = $2
         ORDER BY o.created_at DESC, o.id DESC LIMIT 1",
    )
    .bind(SERVICE_BACKUP_PRINCIPAL)
    .bind(METHOD)
    .fetch_optional(db)
    .await?;
    Ok(row.map(|(operation, age, failure)| Attempt {
        operation,
        age: seconds(age),
        failure,
    }))
}

fn seconds(value: i64) -> Duration {
    Duration::from_secs(u64::try_from(value).unwrap_or(0))
}

/// Admit one service backup. The admission transaction checks again for an
/// active backup, so a manual backup admitted after the fact read wins.
async fn admit(admission: &AdmissionStore, authority_epoch: i64) -> Result<Option<Uuid>, Error> {
    let caller = service_caller(authority_epoch);
    let minted = admission.mint_command(caller, &ServicePolicy).await?;
    let wire_id = minted.command_id.to_string();
    let args = json!({"reason": "Scheduled verified backup"});
    let command = Command {
        caller,
        scope: Scope::Installation,
        method: METHOD,
        wire_id: &wire_id,
        proof: Some(minted.proof()),
        digest: CommandDigest::from_normalized(METHOD, None, &args)?,
        legacy_digest: None,
        removal_scope: RemovalScope::Store,
        removes_content: false,
    };
    // An owned flag: a borrowed capture makes the worker future lose `Send`.
    let busy = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&busy);
    let receipt = admission
        .submit(&command, &ServicePolicy, async move |db| {
            if backup_active(db).await? {
                seen.store(true, Ordering::Relaxed);
                return Err(Error::Conflict);
            }
            let intent = json!({"method": METHOD, "args": args.clone(), "owner_proof_id": null});
            Ok(TransactionWork::new(CommandOutcome::Queue {
                intent: ReceiptBody::Inline(intent),
            }))
        })
        .await;
    match receipt {
        Err(_) if busy.load(Ordering::Relaxed) => Ok(None),
        Ok(receipt) => match receipt.outcome {
            ReceiptOutcome::Operation(operation) => Ok(Some(operation.id)),
            _ => Err(Error::Conflict),
        },
        Err(error) => Err(error),
    }
}

/// The private worker runs a setup-caller operation only for this pair.
pub fn is_service_backup(principal: &str, method: &str) -> bool {
    principal == SERVICE_BACKUP_PRINCIPAL && method == METHOD
}

/// The private worker runs a machine-audience binding as the setup caller.
pub fn private_caller(issuer: Caller<'_>, machine: bool) -> Caller<'_> {
    match issuer {
        Caller::Issuer {
            authority_epoch, ..
        } if machine => service_caller(authority_epoch),
        issuer => issuer,
    }
}

fn service_caller<'a>(authority_epoch: i64) -> Caller<'a> {
    Caller::Setup {
        principal: SERVICE_BACKUP_PRINCIPAL,
        authority_epoch,
    }
}

/// Admit and run only installation-wide `backup_create` for the service.
struct ServicePolicy;

impl Authorize for ServicePolicy {
    async fn authorize(
        &self,
        _: &mut PgConnection,
        caller: Caller<'_>,
        scope: Scope<'_>,
        access: Access<'_>,
    ) -> Result<(), Error> {
        let service = matches!(caller, Caller::Setup { principal, .. }
            if principal == SERVICE_BACKUP_PRINCIPAL);
        let method = match access {
            Access::Mint => METHOD,
            Access::Command { method }
            | Access::Receipt { method }
            | Access::RunOperation { method } => method,
            _ => return Err(Error::Unauthorized),
        };
        if service && scope == Scope::Installation && method == METHOD {
            Ok(())
        } else {
            Err(Error::Unauthorized)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: BackupSchedule = BackupSchedule {
        interval: Duration::from_secs(24 * 60 * 60),
    };

    fn hours(value: u64) -> Duration {
        Duration::from_secs(value * 60 * 60)
    }

    fn attempt(age: Duration, failure: Option<&str>) -> Attempt {
        Attempt {
            operation: Uuid::nil(),
            age,
            failure: failure.map(str::to_owned),
        }
    }

    fn facts(newest: Option<Duration>, active: bool, last: Option<Attempt>) -> ScheduleFacts {
        ScheduleFacts {
            newest,
            active,
            last,
        }
    }

    #[test]
    fn interval_accepts_one_hour_to_one_week() {
        assert_eq!(BackupSchedule::every_hours(0), None);
        assert_eq!(BackupSchedule::every_hours(24), Some(DAY));
        assert!(BackupSchedule::every_hours(168).is_some());
        assert_eq!(BackupSchedule::every_hours(169), None);
    }

    #[test]
    fn a_fresh_backup_or_a_running_backup_waits() {
        assert_eq!(
            decide(&facts(Some(hours(23)), false, None), DAY),
            Decision::Wait
        );
        assert_eq!(
            decide(&facts(Some(hours(30)), true, None), DAY),
            Decision::Wait
        );
        assert_eq!(decide(&facts(None, true, None), DAY), Decision::Wait);
    }

    #[test]
    fn a_missing_or_old_backup_starts_one() {
        let start = Decision::Start {
            after_failure: None,
        };
        assert_eq!(decide(&facts(None, false, None), DAY), start);
        assert_eq!(decide(&facts(Some(hours(24)), false, None), DAY), start);
        let succeeded = attempt(hours(24), None);
        assert_eq!(
            decide(&facts(Some(hours(24)), false, Some(succeeded)), DAY),
            start
        );
    }

    #[test]
    fn a_failed_attempt_waits_one_retry_period_and_is_reported() {
        let recent = attempt(hours(1) - Duration::from_secs(1), Some("BACKUP_IO_ERROR"));
        assert_eq!(
            decide(&facts(Some(hours(25)), false, Some(recent)), DAY),
            Decision::Wait
        );
        let due = attempt(hours(1), Some("BACKUP_IO_ERROR"));
        assert_eq!(
            decide(&facts(Some(hours(25)), false, Some(due)), DAY),
            Decision::Start {
                after_failure: Some((Uuid::nil(), "BACKUP_IO_ERROR".into()))
            }
        );
        let hourly = BackupSchedule::every_hours(1).unwrap();
        let recent_hourly = attempt(Duration::from_secs(14 * 60), Some("BACKUP_IO_ERROR"));
        assert_eq!(
            decide(&facts(Some(hours(2)), false, Some(recent_hourly)), hourly),
            Decision::Wait
        );
        let due_hourly = attempt(Duration::from_secs(15 * 60), Some("BACKUP_IO_ERROR"));
        assert_eq!(
            decide(&facts(Some(hours(2)), false, Some(due_hourly)), hourly),
            Decision::Start {
                after_failure: Some((Uuid::nil(), "BACKUP_IO_ERROR".into()))
            }
        );
    }
}
