use super::{
    Admission, Authority, BucketNames, Error, GLOBAL_LIMIT, Grant, ISSUER_LIMIT, Request,
    lock_grant,
};
use sqlx::{Postgres, Transaction};
use std::time::Duration;
use time::OffsetDateTime;
use tokio::time::{Instant, sleep};
use uuid::Uuid;

const CAPACITY_LOCK: i64 = 0x434c_5452_414e_5346;
const PUT_RETRY_PAUSE: Duration = Duration::from_millis(50);
// An upload has this base time plus one second per PUT_FLOOR_RATE bytes, within the
// configured lifetime. A stalled small upload then stops blocking its commit early.
// CL-625 measured 910 completed live uploads: the slowest took 42.5 s (740 MiB), the slowest
// sustained rate was 801 KiB/s (24 MiB), and the slowest transfer path seen, an 8 MiB
// container download, ran at 193 KiB/s. The base is 5.5 times the slowest small upload
// (10.9 s). The floor rate is 12 times below the slowest upload rate and 3 times below
// that path, so only a dead transfer reaches the deadline. From 52 MiB the cap applies.
const PUT_BASE: Duration = Duration::from_secs(60);
const PUT_FLOOR_RATE: u64 = 64 * 1024;

/// The bounded deadline of one transfer. Downloads keep the configured lifetime.
fn transfer_lifetime(put: bool, bytes: u64, configured: Duration) -> Duration {
    if !put {
        return configured;
    }
    (PUT_BASE + Duration::from_secs(bytes.div_ceil(PUT_FLOOR_RATE))).min(configured)
}

impl Authority {
    pub(in super::super) async fn admit(
        &self,
        req: &Request,
        buckets: &BucketNames,
    ) -> Result<Admission, Error> {
        if let Some(admission) = self.try_admit(req, buckets).await? {
            return Ok(admission);
        }
        // A rolled-back PUT insert is safe to try once more. Release both
        // admission fences and the local lane before waiting, then reauthorize.
        sleep(PUT_RETRY_PAUSE).await;
        self.try_admit(req, buckets)
            .await?
            .ok_or(Error::Unavailable)
    }

    async fn try_admit(
        &self,
        req: &Request,
        buckets: &BucketNames,
    ) -> Result<Option<Admission>, Error> {
        // A single local admission operation can use the capacity lock or a connection. Already
        // admitted streams share the other connection and never wait behind an admission queue.
        let _permit = self
            .admission_lane
            .try_acquire()
            .map_err(|_| Error::Capacity)?;
        let mut tx = self.begin_admission().await?;
        let epoch = self.installation(&mut tx).await?;
        let grant = lock_grant(&mut tx, req.id, epoch, self.incarnation).await?;
        if !grant.matches(req, buckets) {
            return Err(Error::Forbidden);
        }
        let started = Instant::now();
        let lifetime = transfer_lifetime(req.put, grant.bytes, self.lifetime);
        let now = unexpired_grant_clock(&mut tx, req.id).await?;
        let deadline = now + lifetime;
        grant.check_reservation(&mut tx, deadline).await?;
        check_capacity(&mut tx, now, &grant).await?;
        let id = Uuid::new_v4();
        let committed = persist_admission(tx, req, id, now, deadline).await?;
        Ok(committed.then_some(Admission {
            id,
            grant,
            deadline: started + lifetime,
        }))
    }

    async fn begin_admission(&self) -> Result<Transaction<'static, Postgres>, Error> {
        let mut tx = self
            .pool
            .try_begin_with("BEGIN READ WRITE")
            .await?
            .ok_or(Error::Capacity)?;
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(CAPACITY_LOCK)
            .execute(&mut *tx)
            .await?;
        Ok(tx)
    }
}

async fn unexpired_grant_clock(
    tx: &mut Transaction<'_, Postgres>,
    grant: Uuid,
) -> Result<OffsetDateTime, Error> {
    let (now, expires): (OffsetDateTime, OffsetDateTime) = sqlx::query_as(
        "SELECT clock_timestamp(), expires_at FROM checklist.transfer_grants WHERE id=$1",
    )
    .bind(grant)
    .fetch_one(&mut **tx)
    .await?;
    if expires <= now {
        return Err(Error::Forbidden);
    }
    Ok(now)
}

async fn persist_admission(
    mut tx: Transaction<'_, Postgres>,
    req: &Request,
    admission: Uuid,
    now: OffsetDateTime,
    deadline: OffsetDateTime,
) -> Result<bool, Error> {
    if req.put {
        // Distinguish a lock wait at this insert from the ordinary 1.5 s
        // statement deadline, including cancellations sent by an operator.
        sqlx::query("SET LOCAL lock_timeout = '1250ms'")
            .execute(&mut *tx)
            .await?;
    }
    let result = sqlx::query(
        "INSERT INTO checklist.transfer_admissions(id,grant_id,started_at,deadline)
         VALUES ($1,$2,$3,$4)",
    )
    .bind(admission)
    .bind(req.id)
    .bind(now)
    .bind(deadline)
    .execute(&mut *tx)
    .await;
    match result {
        Ok(_) => {
            tx.commit().await?;
            Ok(true)
        }
        Err(error)
            if req.put
                && error
                    .as_database_error()
                    .and_then(|error| error.code())
                    .as_deref()
                    == Some("55P03") =>
        {
            tx.rollback().await?;
            Ok(false)
        }
        Err(error) => Err(error.into()),
    }
}

async fn check_capacity(
    tx: &mut Transaction<'_, Postgres>,
    now: OffsetDateTime,
    grant: &Grant,
) -> Result<(), Error> {
    let (all, issuer): (i64, i64) = sqlx::query_as(
        "SELECT count(*), count(*) FILTER (WHERE g.issuer_id=$2)
             FROM checklist.transfer_admissions a JOIN checklist.transfer_grants g ON g.id=a.grant_id
             WHERE a.finished_at IS NULL AND a.deadline > $1",
    )
    .bind(now)
    .bind(&grant.issuer)
    .fetch_one(&mut **tx)
    .await?;
    if all >= GLOBAL_LIMIT as i64 || issuer >= ISSUER_LIMIT as i64 {
        return Err(Error::Capacity);
    }
    if let Some(upload) = grant.upload {
        let used: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM checklist.transfer_admissions a
                 JOIN checklist.transfer_grants g ON g.id=a.grant_id WHERE g.upload_id=$1)",
        )
        .bind(upload)
        .fetch_one(&mut **tx)
        .await?;
        if used {
            return Err(Error::Forbidden);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Duration, transfer_lifetime};

    const CAP: Duration = Duration::from_secs(15 * 60);
    const MIB: u64 = 1024 * 1024;

    #[test]
    fn small_uploads_get_a_short_bounded_deadline() {
        assert_eq!(
            transfer_lifetime(true, 64 * 1024, CAP),
            Duration::from_secs(61)
        );
        assert_eq!(transfer_lifetime(true, 0, CAP), Duration::from_secs(60));
        assert_eq!(transfer_lifetime(true, MIB, CAP), Duration::from_secs(76));
        assert_eq!(transfer_lifetime(true, 500 * MIB, CAP), CAP);
        assert_eq!(transfer_lifetime(false, 64 * 1024, CAP), CAP);
        let short = Duration::from_secs(2);
        assert_eq!(transfer_lifetime(true, 64 * 1024, short), short);
    }

    /// CL-625: the floor clears every measured legitimate upload with a wide margin,
    /// while a dead transfer of a typical file still expires within a few minutes.
    #[test]
    fn upload_floor_clears_measured_throughput_and_bounds_dead_transfers() {
        // (bytes, seconds): the slowest live uploads by size class and the slowest path.
        let measured = [
            (3_891, 10.9),
            (24 * MIB, 30.7),
            (740 * MIB, 42.5),
            (8 * MIB, 8.0 * 1024.0 / 193.0),
        ];
        for (bytes, seconds) in measured {
            let deadline = transfer_lifetime(true, bytes, CAP).as_secs_f64();
            assert!(deadline >= 3.0 * seconds, "{bytes} bytes: {deadline} s");
        }
        // The CL-618 review case: a 100 MiB upload keeps the full 15 minutes again.
        assert_eq!(transfer_lifetime(true, 100 * MIB, CAP), CAP);
        assert!(transfer_lifetime(true, 51 * MIB, CAP) < CAP);
        // About 90% of live uploads are at most 15 MiB; a dead one expires in 5 minutes.
        assert!(transfer_lifetime(true, 15 * MIB, CAP) <= Duration::from_secs(300));
    }
}
