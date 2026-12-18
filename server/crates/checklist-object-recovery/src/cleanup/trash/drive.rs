use super::{
    Backup, Cleanup, Error, ExactPrescan, Intent, Item, ObjectRow, RecheckExact, Step,
    StoredObject, WorkerPermit, admit::admit, journal as j,
};
use crate::backend::Locator;
use crate::cleanup::{exclusive_effect, lock, primary, schedule};
use sqlx::{Connection, PgConnection, types::Json};
use time::{OffsetDateTime, UtcOffset};
use uuid::Uuid;

pub(super) struct Work {
    pub(super) permit: WorkerPermit,
    pub(super) job: String,
    recheck: Option<RecheckExact>,
    prescan: Option<(Uuid, ExactPrescan)>,
}

pub(super) struct Entry {
    pub(super) ordinal: i64,
    pub(super) item: Item,
}

pub(super) struct PendingCopy {
    pub(super) intent: Uuid,
    pub(super) revision: i64,
    pub(super) live: StoredObject,
    pub(super) trash: Locator,
    pub(super) backup: Backup,
}

type Decision = (&'static str, &'static str);
const UNAUTH: Decision = ("skipped", "authority_changed");
const HOLD_BACKUP: Decision = ("newly_held", "backup_required");

impl Cleanup {
    pub(super) async fn drive(
        &self,
        permit: WorkerPermit,
        recheck: Option<RecheckExact>,
    ) -> Result<Step, Error> {
        let mut db = exclusive_effect(&self.pool, permit.job_id).await?;
        let result = match j::exact_prescan(&mut db, self.incarnation, permit, recheck).await {
            Ok(scan) => self.drive_locked(&mut db, permit, recheck, scan).await,
            Err(error) => Err(error),
        };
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
        scan: Option<(Uuid, ExactPrescan)>,
    ) -> Result<Step, Error> {
        let mut tx = db.begin().await?;
        primary(&mut tx, self.incarnation).await?;
        let (work, authorized) =
            Work::open(&mut tx, permit, recheck, scan, self.incarnation).await?;
        let Some(entry) = work.next(&mut tx).await? else {
            work.finish(&mut tx).await?;
            tx.commit().await?;
            return Ok(Step::Finished);
        };
        let existing = j::intent_for(&mut tx, entry.item.id()).await?;
        if let Some(intent) = work.lock_reconciliation(&mut tx, existing.as_ref()).await? {
            tx.commit().await?;
            self.reconcile(db, &work, &entry, intent).await?;
            return Ok(Step::Recorded);
        }
        let copy = self
            .prepare(&mut tx, &work, &entry, existing, authorized)
            .await?;
        tx.commit().await?;
        match copy {
            Some(copy) => self.finish_copy(db, &work, &entry, copy).await,
            None => Ok(Step::Recorded),
        }
    }

    async fn finish_copy(
        &self,
        db: &mut PgConnection,
        work: &Work,
        entry: &Entry,
        copy: PendingCopy,
    ) -> Result<Step, Error> {
        let backup_bytes = copy.backup.bytes(entry.item.id(), copy.live.proof)?;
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
            entry.skip(db, work, item.reason.as_deref()).await?;
            return Ok(None);
        }
        if !authorized {
            entry.retain(db, work, existing.as_ref(), UNAUTH).await?;
            return Ok(None);
        }
        let Some(object) = work
            .verify_ready(db, entry, existing.as_ref(), false)
            .await?
        else {
            return Ok(None);
        };
        let live = object.live()?;
        if live.locator.bucket() != self.managed.bucket() {
            return Err(Error::Unproved);
        }
        let Some(backup) = j::proof_for(db, &object, None).await? else {
            entry
                .retain(db, work, existing.as_ref(), HOLD_BACKUP)
                .await?;
            return Ok(None);
        };
        let (intent, trash) = self
            .prepare_locator(db, work.permit.job_id, &object, &live, existing)
            .await?;
        let revision = object.revision;
        let copy = PendingCopy {
            intent,
            revision,
            live,
            trash,
            backup,
        };
        Ok(Some(copy))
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
        let current_intent = j::intent_for(db, entry.item.id()).await?;
        if !authorized {
            j::live_worker(db, work.permit, work.kind()).await?;
            entry
                .retain(db, work, current_intent.as_ref(), UNAUTH)
                .await?;
            return Ok(Step::Recorded);
        }
        let Some(target) = work
            .verify_ready(db, entry, current_intent.as_ref(), true)
            .await?
        else {
            return Ok(Step::Recorded);
        };
        copy.check_proof(db, &target, backup_bytes).await?;
        admit(db, work.permit.job_id, entry.item.id(), copy).await?;
        Ok(Step::Admitted)
    }
}

impl Work {
    async fn verify_ready(
        &self,
        db: &mut PgConnection,
        entry: &Entry,
        existing: Option<&Intent>,
        admit_phase: bool,
    ) -> Result<Option<ObjectRow>, Error> {
        let (target, decision) = self.review(db, entry, existing).await?;
        if let Some(decision) = decision {
            let intent = j::intent_for(db, entry.item.id()).await?;
            entry.retain(db, self, intent.as_ref(), decision).await?;
            return Ok(None);
        }
        if !admit_phase && existing.is_some_and(|i| i.cleanup_worker_id != Some(self.permit.job_id))
        {
            entry.skip(db, self, Some("other_intent")).await?;
            return Ok(None);
        }
        if j::blocked(db, entry.item.id()).await? {
            return Err(Error::CaptureBlocked);
        }
        Ok(Some(target.ok_or(Error::Changed)?))
    }
    pub(super) async fn check_exact_scope(&self, db: &mut PgConnection) -> Result<(), Error> {
        if self.is_exact() && j::exact_scope(db, self.permit, true).await?.is_none() {
            return Err(Error::Forbidden);
        }
        Ok(())
    }

    async fn lock_reconciliation(
        &self,
        db: &mut PgConnection,
        existing: Option<&Intent>,
    ) -> Result<Option<Uuid>, Error> {
        let Some(intent) = existing
            .filter(|i| i.cleanup_worker_id == Some(self.permit.job_id) && i.state == "admitted")
        else {
            return Ok(None);
        };
        if self.is_exact() {
            j::lock_exact_receipt(db, &self.job).await?;
        }
        j::live_worker(db, self.permit, self.kind()).await?;
        Ok(Some(intent.id))
    }

    async fn open(
        db: &mut PgConnection,
        permit: WorkerPermit,
        recheck: Option<RecheckExact>,
        prescan: Option<(Uuid, ExactPrescan)>,
        incarnation: Uuid,
    ) -> Result<(Self, bool), Error> {
        let exact = if recheck.is_some() {
            j::exact_scope(db, permit, true).await?
        } else {
            None
        };
        let authorized = recheck.is_some()
            || schedule::worker_authorized(db, permit.job_id, incarnation).await?;
        lock(db).await?;
        let job = match exact {
            Some(job) => job,
            None if recheck.is_none() => {
                j::live_worker(db, permit, "object_clear_schedule").await?
            }
            None => return Err(Error::Forbidden),
        };
        let work = Self {
            permit,
            job,
            recheck,
            prescan,
        };
        Ok((work, authorized))
    }

    pub(super) fn is_exact(&self) -> bool {
        self.recheck.is_some()
    }

    pub(super) fn kind(&self) -> &'static str {
        ["object_clear_schedule", "retention_bytes"][usize::from(self.is_exact())]
    }

    async fn next(&self, db: &mut PgConnection) -> Result<Option<Entry>, Error> {
        let next = if self.is_exact() {
            j::exact_next(db, &self.job, self.permit.job_id)
                .await?
                .map(|i| (i.ordinal, Item::Exact(i)))
        } else {
            schedule::next(db, &self.job)
                .await?
                .map(|(o, Json(i))| (o, Item::Scheduled(i)))
        };
        Ok(next.map(|(ordinal, item)| Entry { ordinal, item }))
    }

    async fn finish(&self, db: &mut PgConnection) -> Result<(), Error> {
        j::live_worker(db, self.permit, self.kind()).await?;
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
        let scan = self
            .prescan
            .as_ref()
            .filter(|p| p.0 == entry.item.id())
            .map(|p| p.1.as_ref());
        let hook = self.recheck.map(|r| (r, scan));
        let domain =
            j::exact_recheck(db, &self.job, &entry.item, existing, self.permit, hook).await?;
        j::live_worker(db, self.permit, self.kind()).await?;
        let object = j::lock_object(db, &entry.item).await?;
        let decision = domain.or_else(|| entry.item.difference(object.as_ref()));
        Ok((object, decision))
    }
}

impl Entry {
    async fn skip(&self, db: &mut PgConnection, work: &Work, r: Option<&str>) -> Result<(), Error> {
        j::record(db, &work.job, self.ordinal, &self.item, "skipped", r).await
    }

    async fn retain(
        &self,
        db: &mut PgConnection,
        work: &Work,
        existing: Option<&Intent>,
        (state, reason): Decision,
    ) -> Result<(), Error> {
        j::abandon(db, existing, work.permit).await?;
        j::record(db, &work.job, self.ordinal, &self.item, state, Some(reason)).await
    }
}

impl PendingCopy {
    async fn check_proof(
        &self,
        db: &mut PgConnection,
        target: &ObjectRow,
        backup: &StoredObject,
    ) -> Result<(), Error> {
        if target.live()?.locator != self.live.locator || target.proof()? != self.live.proof {
            return Err(Error::Unproved);
        }
        let present = j::proof_for(db, target, Some(&self.backup.backup_id))
            .await?
            .ok_or(Error::BackupRequired)?;
        (present.bytes(target.id, self.live.proof)?.locator == backup.locator)
            .then_some(())
            .ok_or(Error::BackupRequired)
    }
}
