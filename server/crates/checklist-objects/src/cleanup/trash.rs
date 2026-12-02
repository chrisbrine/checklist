use super::{Error, ScheduledObject, capture_active, exclusive_effect, lock, primary, schedule};
use crate::{
    backend::Locator,
    backups::{ExactStorage, FileProof, StoredObject},
};
use sqlx::{Connection, PgConnection, PgPool, types::Json};
use time::{OffsetDateTime, UtcOffset};
use uuid::Uuid;

/// The dispatcher supplies the exact shared queue claim, including the epoch.
#[derive(Clone, Copy)]
pub struct WorkerPermit {
    pub job_id: Uuid,
    pub owner: Uuid,
    pub epoch: i64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    Recorded,
    Admitted,
    Finished,
}

pub struct Cleanup {
    pool: PgPool,
    incarnation: Uuid,
    managed: ExactStorage,
    recovery: ExactStorage,
}

#[derive(sqlx::FromRow)]
struct ObjectRow {
    id: Uuid,
    project_id: String,
    ticket_id: String,
    revision: i64,
    object_version: i64,
    policy_revision: i64,
    settings_revision: i64,
    ticket_revision: i64,
    size: i64,
    sha256: Vec<u8>,
    bucket: String,
    object_key: String,
    provider_version: Option<String>,
    state: String,
    retain_until: Option<OffsetDateTime>,
    closed: bool,
    reason: Option<String>,
}

#[derive(sqlx::FromRow)]
struct Intent {
    id: Uuid,
    object_id: Uuid,
    live_revision: i64,
    live_locator: Json<Locator>,
    trash_locator: Json<Locator>,
    state: String,
    cleanup_worker_id: Option<Uuid>,
    backup_id: Option<String>,
}

#[derive(sqlx::FromRow)]
struct Backup {
    backup_id: String,
    bucket: String,
    locator: String,
}

impl Backup {
    fn bytes(&self, proof: FileProof) -> Result<StoredObject, Error> {
        if !self
            .locator
            .starts_with(&format!("system/backups/{}/managed/", self.backup_id))
        {
            return Err(Error::Unproved);
        }
        Ok(StoredObject {
            locator: Locator::new(&self.bucket, &self.locator)?,
            proof,
        })
    }
}

impl ObjectRow {
    fn proof(&self) -> Result<FileProof, Error> {
        Ok(FileProof {
            bytes: self.size.try_into().map_err(|_| Error::Unproved)?,
            sha256: self
                .sha256
                .as_slice()
                .try_into()
                .map_err(|_| Error::Unproved)?,
        })
    }

    fn live(&self) -> Result<StoredObject, Error> {
        let locator = Locator::new(&self.bucket, &self.object_key)?;
        if self.provider_version.is_some() || !locator.is_final_managed() {
            return Err(Error::Unproved);
        }
        Ok(StoredObject {
            locator,
            proof: self.proof()?,
        })
    }

    fn difference(&self, item: &ScheduledObject) -> Option<(&'static str, &'static str)> {
        if (
            self.id,
            self.project_id.as_str(),
            self.ticket_id.as_str(),
            self.revision,
            self.object_version,
            self.policy_revision,
            self.settings_revision,
            self.ticket_revision,
            self.size,
            self.retain_until,
        ) != (
            item.id,
            item.project_id.as_str(),
            item.ticket_id.as_str(),
            item.object_revision,
            item.object_version,
            item.policy_revision,
            item.settings_revision,
            item.ticket_revision,
            item.size,
            Some(item.due_at),
        ) || crate::versions::hash_bytes(&item.sha256)
            .ok()
            .as_ref()
            .map(|h| h.as_slice())
            != Some(self.sha256.as_slice())
            || self.state != "available"
            || !self.closed
        {
            return Some(("changed", "reviewed_state_changed"));
        }
        self.reason.as_deref().map(|reason| match reason {
            "active_hold" | "active_reader" => ("newly_held", "active_hold"),
            "backup_required" => ("newly_held", "backup_required"),
            "ticket_work_pending" => ("newly_held", "pending_check"),
            "active_reference" | "retained_reference" | "reference_unproved" => {
                ("newly_held", "reference_protection")
            }
            _ => ("skipped", "not_eligible"),
        })
    }
}

#[derive(sqlx::FromRow)]
struct Release {
    id: Uuid,
    trash_locator: Json<Locator>,
    size: i64,
    sha256: Vec<u8>,
    verified: bool,
}

impl Cleanup {
    pub fn new(
        pool: PgPool,
        incarnation: Uuid,
        managed: ExactStorage,
        recovery: ExactStorage,
    ) -> Result<Self, Error> {
        if managed.bucket() == recovery.bucket() {
            return Err(Error::Forbidden);
        }
        Ok(Self {
            pool,
            incarnation,
            managed,
            recovery,
        })
    }

    /// Advance one item or reconcile one admitted effect. A return after
    /// admission leaves a durable restart point, with the source and proof fenced.
    pub async fn step(&self, permit: WorkerPermit) -> Result<Step, Error> {
        let mut db = exclusive_effect(&self.pool, permit.job_id).await?;
        let mut tx = db.begin().await?;
        primary(&mut tx, self.incarnation).await?;
        lock(&mut tx).await?;
        let job = live_worker(&mut tx, permit, "object_clear_schedule").await?;
        let current: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM checklist.storage_jobs WHERE id=$1 AND kind='object_clear_schedule'
                            AND details->>'incarnation'=$2)",
        ).bind(&job).bind(self.incarnation.to_string()).fetch_one(&mut *tx).await?;
        if !current {
            return Err(Error::Forbidden);
        }

        let Some((ordinal, Json(item))) = schedule::next(&mut tx, &job).await? else {
            sqlx::query(
                "UPDATE checklist.storage_jobs SET state='complete',completed_at=clock_timestamp()
                         WHERE id=$1 AND item_count=0 AND state='queued'",
            )
            .bind(job)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            return Ok(Step::Finished);
        };
        let existing = intent_for(&mut tx, item.id).await?;
        if let Some(i) = &existing
            && i.cleanup_worker_id == Some(permit.job_id)
            && i.state == "admitted"
        {
            tx.commit().await?;
            self.reconcile(&mut db, permit, &job, ordinal, &item, i.id)
                .await?;
            return Ok(Step::Recorded);
        }
        if item.state != "eligible" {
            schedule::record(
                &mut tx,
                &job,
                ordinal,
                &item,
                "skipped",
                item.reason.as_deref(),
            )
            .await?;
            tx.commit().await?;
            return Ok(Step::Recorded);
        }
        let current = lock_object(&mut tx, &item).await?;
        let decision = current
            .as_ref()
            .map_or(Some(("changed", "object_missing")), |object| {
                object.difference(&item)
            });
        if let Some((state, reason)) = decision {
            abandon(&mut tx, existing.as_ref(), permit).await?;
            schedule::record(&mut tx, &job, ordinal, &item, state, Some(reason)).await?;
            tx.commit().await?;
            return Ok(Step::Recorded);
        }
        if existing
            .as_ref()
            .is_some_and(|i| i.cleanup_worker_id != Some(permit.job_id))
        {
            schedule::record(
                &mut tx,
                &job,
                ordinal,
                &item,
                "skipped",
                Some("other_intent"),
            )
            .await?;
            tx.commit().await?;
            return Ok(Step::Recorded);
        }
        if blocked(&mut tx, item.id).await? {
            return Err(Error::CaptureBlocked);
        }
        let object = current.ok_or(Error::Changed)?;
        let live = object.live()?;
        if live.locator.bucket() != self.managed.bucket() {
            return Err(Error::Unproved);
        }
        let Some(backup) = proof_for(&mut tx, &object, None).await? else {
            abandon(&mut tx, existing.as_ref(), permit).await?;
            schedule::record(
                &mut tx,
                &job,
                ordinal,
                &item,
                "newly_held",
                Some("backup_required"),
            )
            .await?;
            tx.commit().await?;
            return Ok(Step::Recorded);
        };
        let (intent, trash) = if let Some(prior) = existing {
            if prior.live_revision != object.revision || prior.live_locator.0 != live.locator {
                return Err(Error::Unproved);
            }
            (prior.id, prior.trash_locator.0)
        } else {
            let id = Uuid::new_v4();
            let day: OffsetDateTime = sqlx::query_scalar("SELECT clock_timestamp()")
                .fetch_one(&mut *tx)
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
            .bind(permit.job_id)
            .execute(&mut *tx)
            .await?;
            (id, trash)
        };
        tx.commit().await?;

        let backup_bytes = backup.bytes(live.proof)?;
        self.managed.ensure_local_copy(&live, trash.clone()).await?;
        self.recovery.verify(&backup_bytes).await?;

        let mut tx = db.begin().await?;
        primary(&mut tx, self.incarnation).await?;
        lock(&mut tx).await?;
        live_worker(&mut tx, permit, "object_clear_schedule").await?;
        let target = lock_object(&mut tx, &item).await?;
        let decision = target
            .as_ref()
            .map_or(Some(("changed", "object_missing")), |object| {
                object.difference(&item)
            });
        if let Some((state, reason)) = decision {
            let i = intent_for(&mut tx, item.id).await?;
            abandon(&mut tx, i.as_ref(), permit).await?;
            schedule::record(&mut tx, &job, ordinal, &item, state, Some(reason)).await?;
            tx.commit().await?;
            return Ok(Step::Recorded);
        }
        if blocked(&mut tx, item.id).await? {
            return Err(Error::CaptureBlocked);
        }
        let target = target.ok_or(Error::Changed)?;
        if target.live()?.locator != live.locator || target.proof()? != live.proof {
            return Err(Error::Unproved);
        }
        let present = proof_for(&mut tx, &target, Some(&backup.backup_id))
            .await?
            .ok_or(Error::BackupRequired)?;
        if present.bytes(live.proof)?.locator != backup_bytes.locator {
            return Err(Error::BackupRequired);
        }
        let changed = sqlx::query(
            "UPDATE checklist.object_removal_intents
             SET state='admitted',admitted_at=clock_timestamp(),backup_id=$2
             WHERE id=$1 AND cleanup_worker_id=$3 AND live_revision=$4
                 AND live_locator=$5 AND trash_locator=$6 AND state IN ('copying','verified')",
        )
        .bind(intent)
        .bind(&backup.backup_id)
        .bind(permit.job_id)
        .bind(object.revision)
        .bind(Json(&live.locator))
        .bind(Json(&trash))
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if changed != 1 {
            return Err(Error::Changed);
        }
        sqlx::query(
            "INSERT INTO checklist.backup_object_pins(backup_id,object_id,cleanup_job_id,created_at)
             VALUES ($1,$2,$3,clock_timestamp())",
        ).bind(&backup.backup_id).bind(item.id).bind(permit.job_id).execute(&mut *tx).await?;
        sqlx::query(
            "UPDATE checklist.objects SET state='trash_pending',trash_key=$2,updated_at=clock_timestamp() WHERE id=$1",
        ).bind(item.id).bind(trash.key()).execute(&mut *tx).await?;
        sqlx::query(
            "UPDATE checklist.promotion_boundary SET external_effect_admitted=true
                     WHERE promoted_at IS NOT NULL AND NOT external_effect_admitted",
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Step::Admitted)
    }

    async fn reconcile(
        &self,
        db: &mut PgConnection,
        permit: WorkerPermit,
        job: &str,
        ordinal: i64,
        item: &ScheduledObject,
        intent_id: Uuid,
    ) -> Result<(), Error> {
        let mut tx = db.begin().await?;
        primary(&mut tx, self.incarnation).await?;
        lock(&mut tx).await?;
        live_worker(&mut tx, permit, "object_clear_schedule").await?;
        let intent = intent_for(&mut tx, item.id)
            .await?
            .filter(|i| i.id == intent_id && i.state == "admitted")
            .ok_or(Error::Changed)?;
        let object = lock_object(&mut tx, item).await?.ok_or(Error::Unproved)?;
        let live = object.live()?;
        if live.locator != intent.live_locator.0
            || intent.live_revision != object.revision
            || object.state != "trash_pending"
        {
            return Err(Error::Unproved);
        }
        let trash = StoredObject {
            locator: intent.trash_locator.0,
            proof: live.proof,
        };
        let backup_id = intent.backup_id.as_deref().ok_or(Error::Unproved)?;
        let proof = proof_for(&mut tx, &object, Some(backup_id))
            .await?
            .ok_or(Error::BackupRequired)?;
        let pinned:bool=sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM checklist.backup_object_pins
                           WHERE backup_id=$1 AND object_id=$2 AND cleanup_job_id=$3 AND released_at IS NULL)",
        ).bind(backup_id).bind(item.id).bind(permit.job_id).fetch_one(&mut *tx).await?;
        if !pinned {
            return Err(Error::BackupRequired);
        }
        tx.commit().await?;

        self.recovery.verify(&proof.bytes(live.proof)?).await?;
        self.managed.verify(&trash).await?;
        if !self.managed.absent(&live.locator).await? {
            self.managed.remove(&live.locator).await?;
        }
        if !self.managed.absent(&live.locator).await? {
            return Err(Error::Unproved);
        }
        self.managed.verify(&trash).await?;

        let mut tx = db.begin().await?;
        primary(&mut tx, self.incarnation).await?;
        lock(&mut tx).await?;
        live_worker(&mut tx, permit, "object_clear_schedule").await?;
        let changed=sqlx::query(
            "UPDATE checklist.object_removal_intents SET state='reconciled',finished_at=clock_timestamp()
             WHERE id=$1 AND state='admitted' AND backup_id=$2",
        ).bind(intent_id).bind(backup_id).execute(&mut *tx).await?.rows_affected();
        if changed != 1 {
            return Err(Error::Changed);
        }
        sqlx::query(
            "UPDATE checklist.objects o SET state='trashed',revision=revision+1,trashed_at=i.finished_at,
                    trash_expires_at=i.finished_at+interval '720 hours',updated_at=i.finished_at
             FROM checklist.object_removal_intents i WHERE i.id=$1 AND o.id=i.object_id AND o.state='trash_pending'",
        ).bind(intent_id).execute(&mut *tx).await?;
        sqlx::query(
            "UPDATE checklist.object_references SET active=false
             WHERE object_id=$1 AND ref_kind='object_series' AND representation='current' AND active",
        ).bind(item.id).execute(&mut *tx).await?;
        sqlx::query(
            "UPDATE checklist.backup_object_pins SET released_at=clock_timestamp()
             WHERE backup_id=$1 AND object_id=$2 AND cleanup_job_id=$3 AND released_at IS NULL",
        )
        .bind(backup_id)
        .bind(item.id)
        .bind(permit.job_id)
        .execute(&mut *tx)
        .await?;
        schedule::record(&mut tx, job, ordinal, item, "removed", None).await?;
        tx.commit().await?;
        Ok(())
    }

    /// A bounded page for the existing maintenance dispatcher. Protected
    /// objects are never enumerated through Garage or selected by key prefix.
    pub async fn due_trash(
        &self,
        after: Option<(OffsetDateTime, Uuid)>,
    ) -> Result<Vec<(OffsetDateTime, Uuid)>, Error> {
        let mut tx = self.pool.begin().await?;
        primary(&mut tx, self.incarnation).await?;
        let (time, id) = after.unzip();
        let page=sqlx::query_as(
            "SELECT trash_expires_at,id FROM checklist.objects
             WHERE bucket_role='managed' AND state='trashed' AND trash_expires_at<=statement_timestamp()
               AND ($1::timestamptz IS NULL OR (trash_expires_at,id)>($1,$2::uuid))
             ORDER BY trash_expires_at,id LIMIT 128",
        ).bind(time).bind(id).fetch_all(&mut *tx).await?;
        tx.commit().await?;
        Ok(page)
    }

    /// Abandoned copies have no restore authority. Enumerate only journaled
    /// intents, including those whose schedule document or result has expired.
    pub async fn due_abandoned(
        &self,
        after: Option<(OffsetDateTime, Uuid)>,
    ) -> Result<Vec<(OffsetDateTime, Uuid)>, Error> {
        let mut tx = self.pool.begin().await?;
        primary(&mut tx, self.incarnation).await?;
        let (time, id) = after.unzip();
        let page = sqlx::query_as(
            "SELECT finished_at,id FROM checklist.object_removal_intents
             WHERE state='abandoned' AND released_at IS NULL AND cleanup_worker_id IS NOT NULL
               AND finished_at IS NOT NULL
               AND ($1::timestamptz IS NULL OR (finished_at,id)>($1,$2::uuid))
             ORDER BY finished_at,id LIMIT 128",
        )
        .bind(time)
        .bind(id)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(page)
    }

    /// Retire the intent's private duplicate after its previous writer stops.
    /// A retry after a lost delete reply proves absence at the same locator.
    pub async fn retire_abandoned(&self, intent: Uuid) -> Result<(), Error> {
        let mut db = exclusive_effect(&self.pool, intent).await?;
        let mut tx = db.begin().await?;
        primary(&mut tx, self.incarnation).await?;
        let (object, Json(locator), retired): (Uuid, Json<Locator>, bool) = sqlx::query_as(
            "SELECT i.object_id,i.trash_locator::jsonb,i.released_at IS NOT NULL
             FROM checklist.object_removal_intents i
             WHERE i.id=$1 AND i.state='abandoned' AND i.cleanup_worker_id IS NOT NULL
              AND NOT EXISTS (SELECT FROM checklist.objects o
                 WHERE o.bucket=i.trash_locator->>'bucket'
                   AND (o.object_key=i.trash_locator->>'key' OR o.trash_key=i.trash_locator->>'key'))
             FOR SHARE OF i",
        ).bind(intent).fetch_optional(&mut *tx).await?.ok_or(Error::Changed)?;
        tx.commit().await?;
        if retired {
            return Ok(());
        }
        let exact = locator
            .key()
            .strip_prefix("trash/held/")
            .and_then(|key| key.split_once('/'));
        if locator.bucket() != self.managed.bucket()
            || exact.is_none_or(|(_, tail)| tail != format!("{object}/{intent}"))
        {
            return Err(Error::Unproved);
        }
        if !self.managed.absent(&locator).await? {
            self.managed.remove(&locator).await?;
        }
        if !self.managed.absent(&locator).await? {
            return Err(Error::Unproved);
        }
        let mut tx = db.begin().await?;
        primary(&mut tx, self.incarnation).await?;
        sqlx::query(
            "UPDATE checklist.object_removal_intents SET released_at=clock_timestamp()
             WHERE id=$1 AND state='abandoned' AND released_at IS NULL",
        )
        .bind(intent)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Reserve an exact protected source for an authorized restore. The caller
    /// releases the hold only after the existing 4A publisher or its stopped
    /// worker has resolved the fresh version's effect.
    pub async fn hold_trash(
        &self,
        db: &mut PgConnection,
        issuer: &crate::versions::Issuer<'_>,
        project: &str,
        object: Uuid,
        revision: i64,
    ) -> Result<Uuid, Error> {
        if !issuer.owner {
            return Err(Error::Forbidden);
        }
        issuer
            .lock(db, project)
            .await
            .map_err(|_| Error::Forbidden)?;
        lock(db).await?;
        let valid:Option<i32>=sqlx::query_scalar(
            "SELECT 1 FROM checklist.objects o JOIN checklist.object_removal_intents i ON i.object_id=o.id
             WHERE o.id=$1 AND o.project_id=$2 AND o.revision=$3 AND o.state='trashed'
               AND o.bucket_role='managed' AND i.state='reconciled' AND i.release_dispatched_at IS NULL
             FOR UPDATE OF o NOWAIT",
        ).bind(object).bind(project).bind(revision).fetch_optional(&mut *db).await?;
        if valid.is_none() {
            return Err(Error::Changed);
        }
        let hold = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO checklist.storage_holds(id,project_id,object_id,revision,owner_reference_id,kind,state)
             VALUES($1,$2,$3,1,$4,'trash_restore','active')",
        ).bind(hold.to_string()).bind(project).bind(object).bind(issuer.id).execute(db).await?;
        Ok(hold)
    }

    /// Operator-side read into private staging. Return no locator. The
    /// caller publishes with new authority and a fresh 4A version reservation.
    pub async fn read_trash(
        &self,
        hold: Uuid,
        writer: impl tokio::io::AsyncWrite + Unpin,
    ) -> Result<FileProof, Error> {
        let mut tx = self.pool.begin().await?;
        primary(&mut tx, self.incarnation).await?;
        let (locator, size, digest): (Json<Locator>, i64, Vec<u8>) = sqlx::query_as(
            "SELECT i.trash_locator::jsonb,o.size::bigint,o.sha256::bytea
             FROM checklist.storage_holds h JOIN checklist.objects o ON o.id=h.object_id
             JOIN checklist.object_removal_intents i ON i.object_id=o.id
             WHERE h.id=$1 AND h.kind='trash_restore' AND h.state='active'
               AND o.state='trashed' AND i.state='reconciled' AND i.release_dispatched_at IS NULL",
        )
        .bind(hold.to_string())
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::Forbidden)?;
        tx.commit().await?;
        let source = StoredObject {
            locator: locator.0,
            proof: FileProof {
                bytes: size.try_into().map_err(|_| Error::Unproved)?,
                sha256: digest.try_into().map_err(|_| Error::Unproved)?,
            },
        };
        self.managed.download(&source, writer).await?;
        Ok(source.proof)
    }

    /// The lifecycle prefix has no readers and can expire independently. A
    /// documented repair case retains the original protected copy if its
    /// exact release cannot be proved after an unknown copy outcome.
    pub async fn release(&self, object: Uuid) -> Result<(), Error> {
        let mut db = exclusive_effect(&self.pool, object).await?;
        let mut tx = db.begin().await?;
        primary(&mut tx, self.incarnation).await?;
        lock(&mut tx).await?;
        let entry: Option<Release> = sqlx::query_as(
            "SELECT i.id,i.trash_locator,o.size::bigint,o.sha256::bytea,
                    i.release_verified_at IS NOT NULL AS verified
             FROM checklist.objects o JOIN checklist.object_removal_intents i ON i.object_id=o.id
             WHERE o.id=$1 AND o.bucket_role='managed' AND o.state='trashed' AND NOT o.hold
               AND o.trash_expires_at<=clock_timestamp() AND i.state='reconciled' AND i.released_at IS NULL
               AND NOT EXISTS(SELECT FROM checklist.storage_holds h WHERE h.object_id=o.id
                   AND h.state='active' AND (h.expires_at IS NULL OR h.expires_at>clock_timestamp()))
             FOR UPDATE OF o,i",
        ).bind(object).fetch_optional(&mut *tx).await?;
        let Release {
            id,
            trash_locator: Json(locator),
            size,
            sha256,
            verified,
        } = entry.ok_or(Error::Changed)?;
        if !verified && blocked(&mut tx, object).await? {
            return Err(Error::CaptureBlocked);
        }
        if !locator.key().starts_with("trash/held/") || locator.bucket() != self.managed.bucket() {
            return Err(Error::Unproved);
        }
        sqlx::query(
            "UPDATE checklist.object_removal_intents SET release_dispatched_at=clock_timestamp()
             WHERE id=$1 AND release_dispatched_at IS NULL",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let source = StoredObject {
            locator,
            proof: FileProof {
                bytes: size.try_into().map_err(|_| Error::Unproved)?,
                sha256: sha256.try_into().map_err(|_| Error::Unproved)?,
            },
        };
        let target = self
            .managed
            .locator(&format!("trash/expire/{object}/{id}"))?;
        if !verified {
            self.managed.ensure_local_copy(&source, target).await?;
            let mut tx = db.begin().await?;
            primary(&mut tx, self.incarnation).await?;
            lock(&mut tx).await?;
            if blocked(&mut tx, object).await? {
                return Err(Error::CaptureBlocked);
            }
            let admitted = sqlx::query(
                "UPDATE checklist.object_removal_intents SET release_verified_at=coalesce(release_verified_at,clock_timestamp())
                 WHERE id=$1 AND release_dispatched_at IS NOT NULL AND released_at IS NULL",
            ).bind(id).execute(&mut *tx).await?.rows_affected();
            if admitted != 1 {
                return Err(Error::Changed);
            }
            tx.commit().await?;
        }
        if !self.managed.absent(&source.locator).await? {
            self.managed.remove(&source.locator).await?;
        }
        if !self.managed.absent(&source.locator).await? {
            return Err(Error::Unproved);
        }
        let mut tx = db.begin().await?;
        primary(&mut tx, self.incarnation).await?;
        lock(&mut tx).await?;
        sqlx::query(
            "UPDATE checklist.object_removal_intents SET released_at=clock_timestamp()
             WHERE id=$1 AND released_at IS NULL AND release_verified_at IS NOT NULL",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE checklist.objects SET state='expired',revision=revision+1,updated_at=clock_timestamp()
             WHERE id=$1 AND state='trashed'",
        ).bind(object).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(())
    }
}

async fn blocked(db: &mut PgConnection, object: Uuid) -> Result<bool, Error> {
    if capture_active(db).await? {
        return Ok(true);
    }
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.backup_capture_locators
                       WHERE object_id=$1 AND released_at IS NULL)",
    )
    .bind(object)
    .fetch_one(db)
    .await?)
}

async fn lock_object(
    db: &mut PgConnection,
    item: &ScheduledObject,
) -> Result<Option<ObjectRow>, Error> {
    sqlx::query("SELECT 1 FROM checklist.projects WHERE id=$1 FOR SHARE")
        .bind(&item.project_id)
        .execute(&mut *db)
        .await?;
    sqlx::query("SELECT 1 FROM checklist.tickets WHERE project_id=$1 AND id=$2 FOR SHARE")
        .bind(&item.project_id)
        .bind(&item.ticket_id)
        .execute(&mut *db)
        .await?;
    Ok(sqlx::query_as(
        "SELECT o.id,o.project_id::text,o.ticket_id::text,o.revision::bigint,o.object_version::bigint,
                p.policy_revision::bigint,p.settings_revision::bigint,t.revision::bigint AS ticket_revision,
                o.size::bigint,o.sha256::bytea,o.bucket,o.object_key,o.provider_version,o.state,o.retain_until,
                t.closed_at IS NOT NULL AND (t.purged OR coalesce(s.category IN ('done','completed','canceled','cancelled'),false)) AS closed,
                checklist.clear_object_reason(o,clock_timestamp()) AS reason
         FROM checklist.objects o JOIN checklist.tickets t ON (o.project_id,o.ticket_id)=(t.project_id,t.id)
         JOIN checklist.projects p ON p.id=t.project_id
         LEFT JOIN checklist.statuses s ON (s.project_id,s.id)=(t.project_id,t.status_id)
         WHERE o.id=$1 AND o.project_id=$2 AND o.ticket_id=$3 AND o.bucket_role='managed'
         FOR UPDATE OF o NOWAIT",
    ).bind(item.id).bind(&item.project_id).bind(&item.ticket_id).fetch_optional(db).await?)
}

async fn intent_for(db: &mut PgConnection, id: Uuid) -> Result<Option<Intent>, Error> {
    Ok(sqlx::query_as(
        "SELECT id,object_id,live_revision::bigint,live_locator::jsonb,trash_locator::jsonb,state,
                cleanup_worker_id,backup_id::text
         FROM checklist.object_removal_intents
         WHERE object_id=$1 AND state IN ('copying','verified','admitted') FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(db)
    .await?)
}

async fn abandon(
    db: &mut PgConnection,
    intent: Option<&Intent>,
    permit: WorkerPermit,
) -> Result<(), Error> {
    if let Some(i) = intent
        && i.cleanup_worker_id == Some(permit.job_id)
    {
        sqlx::query(
            "UPDATE checklist.object_removal_intents SET state='abandoned',finished_at=clock_timestamp()
             WHERE id=$1 AND object_id=$2 AND state IN ('copying','verified')",
        ).bind(i.id).bind(i.object_id).execute(db).await?;
    }
    Ok(())
}

async fn proof_for(
    db: &mut PgConnection,
    object: &ObjectRow,
    backup: Option<&str>,
) -> Result<Option<Backup>, Error> {
    Ok(sqlx::query_as(
        "SELECT b.backup_id::text,m.bucket,b.locator
         FROM checklist.backup_objects b JOIN checklist.backup_generations g ON g.id=b.backup_id
         JOIN checklist.objects m ON m.id=g.manifest_object
         WHERE b.object_id=$1 AND b.size=$2 AND b.sha256=$3 AND b.provider_version IS NULL
           AND g.state='complete' AND g.cleanup_proof_order IS NOT NULL AND g.verified_at IS NOT NULL
           AND m.state='available' AND m.bucket_role='operator_recovery' AND m.sha256=g.manifest_sha256
           AND ($4::text IS NULL OR b.backup_id=$4)
         ORDER BY g.cleanup_proof_order DESC LIMIT 1",
    ).bind(object.id).bind(object.size).bind(&object.sha256).bind(backup).fetch_optional(db).await?)
}

pub(crate) async fn live_worker(
    db: &mut PgConnection,
    permit: WorkerPermit,
    kind: &str,
) -> Result<String, Error> {
    sqlx::query_scalar(
        "SELECT target_id::text FROM checklist.worker_jobs
         WHERE id=$1 AND lease_owner=$2 AND lease_epoch=$3 AND kind=$4 AND state='leased'
           AND lease_until>clock_timestamp() FOR UPDATE",
    )
    .bind(permit.job_id)
    .bind(permit.owner)
    .bind(permit.epoch)
    .bind(kind)
    .fetch_optional(db)
    .await?
    .ok_or(Error::Forbidden)
}
