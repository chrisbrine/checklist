use super::{
    Backup, Cleanup, Error, Intent, Item, ObjectRow, RecheckExact, Step, StoredObject,
    WorkerPermit,
    journal::{
        abandon, blocked, exact_next, exact_recheck, exact_scope, intent_for, live_worker,
        lock_exact_receipt, lock_object, proof_for, record,
    },
};
use crate::{
    backend::Locator,
    cleanup::{exclusive_effect, lock, primary, schedule},
};
use sqlx::{Connection, PgConnection, types::Json};
use time::{OffsetDateTime, UtcOffset};
use uuid::Uuid;

pub(super) struct Work {
    pub(super) permit: WorkerPermit,
    pub(super) job: String,
    recheck: Option<RecheckExact>,
}

pub(super) struct Entry {
    pub(super) ordinal: i64,
    pub(super) item: Item,
}

struct PendingCopy {
    intent: Uuid,
    revision: i64,
    live: StoredObject,
    trash: Locator,
    backup: Backup,
}

type Decision = (&'static str, &'static str);

impl Cleanup {
    pub(super) async fn drive(
        &self,
        permit: WorkerPermit,
        recheck: Option<RecheckExact>,
    ) -> Result<Step, Error> {
        let mut db = exclusive_effect(&self.pool, permit.job_id).await?;
        let result = self.drive_locked(&mut db, permit, recheck).await;
        // Wait for the server to unlock before the next step can use another connection.
        // If this caller is cancelled during release, the unlock still runs.
        let release = tokio::spawn(async move { db.release_now().await })
            .await
            .map_err(|_| Error::Unproved);
        let step = result?;
        release??;
        Ok(step)
    }

    async fn drive_locked(
        &self,
        db: &mut PgConnection,
        permit: WorkerPermit,
        recheck: Option<RecheckExact>,
    ) -> Result<Step, Error> {
        let mut tx = db.begin().await?;
        primary(&mut tx, self.incarnation).await?;
        let (work, authorized) = Work::open(&mut tx, permit, recheck, self.incarnation).await?;
        let Some(entry) = work.next(&mut tx).await? else {
            work.finish(&mut tx).await?;
            tx.commit().await?;
            return Ok(Step::Finished);
        };
        let existing = intent_for(&mut tx, entry.item.id()).await?;
        if let Some(intent) = work.lock_reconciliation(&mut tx, existing.as_ref()).await? {
            tx.commit().await?;
            self.reconcile(db, &work, &entry, intent).await?;
            return Ok(Step::Recorded);
        }
        let copy = self
            .prepare(&mut tx, &work, &entry, existing, authorized)
            .await?;
        tx.commit().await?;
        let Some(copy) = copy else {
            return Ok(Step::Recorded);
        };
        self.finish_copy(db, &work, &entry, copy).await
    }

    async fn finish_copy(
        &self,
        db: &mut PgConnection,
        work: &Work,
        entry: &Entry,
        copy: PendingCopy,
    ) -> Result<Step, Error> {
        let backup_bytes = copy.backup.bytes(copy.live.proof)?;
        self.managed
            .ensure_local_copy(&copy.live, copy.trash.clone())
            .await?;
        self.recovery.verify(&backup_bytes).await?;

        let mut tx = db.begin().await?;
        let step = self
            .admit_verified(&mut tx, work, entry, &copy, &backup_bytes)
            .await?;
        tx.commit().await?;
        Ok(step)
    }

    async fn prepare(
        &self,
        db: &mut PgConnection,
        work: &Work,
        entry: &Entry,
        existing: Option<Intent>,
        authorized: bool,
    ) -> Result<Option<PendingCopy>, Error> {
        if let Item::Scheduled(item) = &entry.item
            && item.state != "eligible"
        {
            entry
                .record(db, work, "skipped", item.reason.as_deref())
                .await?;
            return Ok(None);
        }
        if !authorized {
            entry
                .skip_authority_changed(db, work, existing.as_ref())
                .await?;
            return Ok(None);
        }
        let (current, decision) = work.review(db, entry, existing.as_ref()).await?;
        if let Some(decision) = decision {
            entry.retain(db, work, existing.as_ref(), decision).await?;
            return Ok(None);
        }
        if existing
            .as_ref()
            .is_some_and(|i| i.cleanup_worker_id != Some(work.permit.job_id))
        {
            entry
                .record(db, work, "skipped", Some("other_intent"))
                .await?;
            return Ok(None);
        }
        if blocked(db, entry.item.id()).await? {
            return Err(Error::CaptureBlocked);
        }
        let object = current.ok_or(Error::Changed)?;
        let live = object.live()?;
        if live.locator.bucket() != self.managed.bucket() {
            return Err(Error::Unproved);
        }
        let Some(backup) = proof_for(db, &object, None).await? else {
            entry
                .retain(
                    db,
                    work,
                    existing.as_ref(),
                    ("newly_held", "backup_required"),
                )
                .await?;
            return Ok(None);
        };
        let (intent, trash) = self
            .prepare_locator(db, work.permit.job_id, &object, &live, existing)
            .await?;
        Ok(Some(PendingCopy {
            intent,
            revision: object.revision,
            live,
            trash,
            backup,
        }))
    }

    async fn prepare_locator(
        &self,
        db: &mut PgConnection,
        worker: Uuid,
        object: &ObjectRow,
        live: &StoredObject,
        existing: Option<Intent>,
    ) -> Result<(Uuid, Locator), Error> {
        if let Some(prior) = existing {
            if prior.live_revision != object.revision || prior.live_locator.0 != live.locator {
                return Err(Error::Unproved);
            }
            return Ok((prior.id, prior.trash_locator.0));
        }
        let id = Uuid::new_v4();
        let day: OffsetDateTime = sqlx::query_scalar("SELECT clock_timestamp()")
            .fetch_one(&mut *db)
            .await?;
        let trash = self.managed.locator(&format!(
            "trash/held/{}/{}/{id}",
            day.to_offset(UtcOffset::UTC).date(),
            object.id
        ))?;
        sqlx::query(
            "INSERT INTO checklist.object_removal_intents
                  (id,object_id,live_revision,live_locator,trash_locator,state,cleanup_worker_id)
                 VALUES ($1,$2,$3,$4,$5,'copying',$6)",
        )
        .bind(id)
        .bind(object.id)
        .bind(object.revision)
        .bind(Json(&live.locator))
        .bind(Json(&trash))
        .bind(worker)
        .execute(&mut *db)
        .await?;
        Ok((id, trash))
    }

    async fn admit_verified(
        &self,
        db: &mut PgConnection,
        work: &Work,
        entry: &Entry,
        copy: &PendingCopy,
        backup_bytes: &StoredObject,
    ) -> Result<Step, Error> {
        primary(db, self.incarnation).await?;
        work.check_exact_scope(db).await?;
        let authorized = work.is_exact()
            || schedule::worker_authorized(db, work.permit.job_id, self.incarnation).await?;
        lock(db).await?;
        let current_intent = intent_for(db, entry.item.id()).await?;
        if !authorized {
            live_worker(db, work.permit, work.kind()).await?;
            entry
                .skip_authority_changed(db, work, current_intent.as_ref())
                .await?;
            return Ok(Step::Recorded);
        }
        let (target, decision) = work.review(db, entry, current_intent.as_ref()).await?;
        if let Some(decision) = decision {
            let intent = intent_for(db, entry.item.id()).await?;
            entry.retain(db, work, intent.as_ref(), decision).await?;
            return Ok(Step::Recorded);
        }
        if blocked(db, entry.item.id()).await? {
            return Err(Error::CaptureBlocked);
        }
        let target = target.ok_or(Error::Changed)?;
        copy.check_proof(db, &target, backup_bytes).await?;
        admit(db, work.permit.job_id, entry.item.id(), copy).await?;
        Ok(Step::Admitted)
    }
}

impl Work {
    async fn lock_reconciliation(
        &self,
        db: &mut PgConnection,
        existing: Option<&Intent>,
    ) -> Result<Option<Uuid>, Error> {
        let Some(intent) = existing else {
            return Ok(None);
        };
        if intent.cleanup_worker_id != Some(self.permit.job_id) || intent.state != "admitted" {
            return Ok(None);
        }
        if self.is_exact() {
            lock_exact_receipt(db, &self.job).await?;
        }
        live_worker(db, self.permit, self.kind()).await?;
        Ok(Some(intent.id))
    }
}

impl Work {
    async fn open(
        db: &mut PgConnection,
        permit: WorkerPermit,
        recheck: Option<RecheckExact>,
        incarnation: Uuid,
    ) -> Result<(Self, bool), Error> {
        let exact = if recheck.is_some() {
            exact_scope(db, permit).await?
        } else {
            None
        };
        let authorized = recheck.is_some()
            || schedule::worker_authorized(db, permit.job_id, incarnation).await?;
        lock(db).await?;
        let job = match exact {
            Some(job) => job,
            None if recheck.is_none() => live_worker(db, permit, "object_clear_schedule").await?,
            None => return Err(Error::Forbidden),
        };
        Ok((
            Self {
                permit,
                job,
                recheck,
            },
            authorized,
        ))
    }

    pub(super) fn is_exact(&self) -> bool {
        self.recheck.is_some()
    }

    pub(super) fn kind(&self) -> &'static str {
        if self.is_exact() {
            "retention_bytes"
        } else {
            "object_clear_schedule"
        }
    }

    pub(super) async fn check_exact_scope(&self, db: &mut PgConnection) -> Result<(), Error> {
        if self.is_exact() {
            exact_scope(db, self.permit)
                .await?
                .ok_or(Error::Forbidden)?;
        }
        Ok(())
    }

    async fn next(&self, db: &mut PgConnection) -> Result<Option<Entry>, Error> {
        let next = if self.is_exact() {
            exact_next(db, &self.job, self.permit.job_id)
                .await?
                .map(|item| (item.ordinal, Item::Exact(item)))
        } else {
            schedule::next(db, &self.job)
                .await?
                .map(|(ordinal, Json(item))| (ordinal, Item::Scheduled(item)))
        };
        Ok(next.map(|(ordinal, item)| Entry { ordinal, item }))
    }

    async fn finish(&self, db: &mut PgConnection) -> Result<(), Error> {
        live_worker(db, self.permit, self.kind()).await?;
        if self.is_exact() {
            return Ok(());
        }
        sqlx::query(
            "UPDATE checklist.storage_jobs SET state='complete',completed_at=clock_timestamp()
                         WHERE id=$1 AND item_count=0 AND state='queued'",
        )
        .bind(&self.job)
        .execute(db)
        .await?;
        Ok(())
    }

    async fn review(
        &self,
        db: &mut PgConnection,
        entry: &Entry,
        existing: Option<&Intent>,
    ) -> Result<(Option<ObjectRow>, Option<Decision>), Error> {
        let domain = exact_recheck(
            db,
            &self.job,
            &entry.item,
            existing,
            self.permit,
            self.recheck,
        )
        .await?;
        live_worker(db, self.permit, self.kind()).await?;
        let object = lock_object(db, &entry.item).await?;
        let decision = domain.or_else(|| entry.item.difference(object.as_ref()));
        Ok((object, decision))
    }
}

impl Entry {
    async fn record(
        &self,
        db: &mut PgConnection,
        work: &Work,
        state: &str,
        reason: Option<&str>,
    ) -> Result<(), Error> {
        record(db, &work.job, self.ordinal, &self.item, state, reason).await
    }

    async fn skip_authority_changed(
        &self,
        db: &mut PgConnection,
        work: &Work,
        existing: Option<&Intent>,
    ) -> Result<(), Error> {
        self.retain(db, work, existing, ("skipped", "authority_changed"))
            .await
    }

    async fn retain(
        &self,
        db: &mut PgConnection,
        work: &Work,
        existing: Option<&Intent>,
        (state, reason): Decision,
    ) -> Result<(), Error> {
        abandon(db, existing, work.permit).await?;
        self.record(db, work, state, Some(reason)).await
    }
}

impl PendingCopy {
    async fn check_proof(
        &self,
        db: &mut PgConnection,
        target: &ObjectRow,
        backup_bytes: &StoredObject,
    ) -> Result<(), Error> {
        if target.live()?.locator != self.live.locator || target.proof()? != self.live.proof {
            return Err(Error::Unproved);
        }
        let present = proof_for(db, target, Some(&self.backup.backup_id))
            .await?
            .ok_or(Error::BackupRequired)?;
        if present.bytes(self.live.proof)?.locator != backup_bytes.locator {
            return Err(Error::BackupRequired);
        }
        Ok(())
    }
}

async fn admit(
    db: &mut PgConnection,
    worker: Uuid,
    object: Uuid,
    copy: &PendingCopy,
) -> Result<(), Error> {
    let changed = sqlx::query(
        "UPDATE checklist.object_removal_intents
             SET state='admitted',admitted_at=clock_timestamp(),backup_id=$2
             WHERE id=$1 AND cleanup_worker_id=$3 AND live_revision=$4
                 AND live_locator=$5 AND trash_locator=$6 AND state IN ('copying','verified')",
    )
    .bind(copy.intent)
    .bind(&copy.backup.backup_id)
    .bind(worker)
    .bind(copy.revision)
    .bind(Json(&copy.live.locator))
    .bind(Json(&copy.trash))
    .execute(&mut *db)
    .await?
    .rows_affected();
    if changed != 1 {
        return Err(Error::Changed);
    }
    sqlx::query(
        "INSERT INTO checklist.backup_object_pins(backup_id,object_id,cleanup_job_id,created_at)
             VALUES ($1,$2,$3,clock_timestamp())",
    )
    .bind(&copy.backup.backup_id)
    .bind(object)
    .bind(worker)
    .execute(&mut *db)
    .await?;
    sqlx::query(
            "UPDATE checklist.objects SET state='trash_pending',trash_key=$2,updated_at=clock_timestamp() WHERE id=$1",
        ).bind(object).bind(copy.trash.key()).execute(&mut *db).await?;
    sqlx::query(
        "UPDATE checklist.promotion_boundary SET external_effect_admitted=true
                     WHERE promoted_at IS NOT NULL AND NOT external_effect_admitted",
    )
    .execute(&mut *db)
    .await?;
    Ok(())
}
