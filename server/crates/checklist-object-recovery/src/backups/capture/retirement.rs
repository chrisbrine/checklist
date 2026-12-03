use serde::Deserialize;
use sqlx::{Connection, PgConnection};
use tokio::io::BufReader;
use uuid::Uuid;

use super::super::FileProof;
use super::{
    CAPTURE_TIMEOUT, Captures, Error, Locator, MAX_CAPTURE_OBJECTS, StoredObject, exclusive_effect,
    lock,
    manifest::{ManifestHeader, ManifestObject, read_line},
    primary,
};

/// The private worker constructs this only after all exact moves have been
/// reconciled. The terminal callback passes it to the 3Hb tombstone writer.
pub struct VerifiedRetirement {
    generation: Uuid,
    intent: serde_json::Value,
}

impl VerifiedRetirement {
    pub fn into_binding(self) -> (Uuid, serde_json::Value) {
        (self.generation, self.intent)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RetirementBinding {
    intent_id: Uuid,
    manifest: ManifestLocator,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestLocator {
    object_id: Uuid,
    bucket: String,
    key: String,
    object_revision: i64,
    provider_version: Option<String>,
    size: i64,
    sha256: String,
}

impl ManifestLocator {
    fn source(&self, generation: Uuid, bucket: &str) -> Result<StoredObject, Error> {
        if self.provider_version.is_some()
            || self.object_revision < 1
            || self.bucket != bucket
            || self.key != format!("system/backups/{generation}/manifest/{}", self.object_id)
        {
            return Err(Error::Unproved);
        }
        let proof = FileProof {
            bytes: self.size.try_into().map_err(|_| Error::Unproved)?,
            sha256: crate::versions::hash_bytes(&self.sha256).map_err(|_| Error::Unproved)?,
        };
        Ok(StoredObject {
            locator: Locator::new(&self.bucket, &self.key)?,
            proof,
        })
    }
}

struct RetirementRun<'a> {
    generation: Uuid,
    receipt: String,
    intent: &'a serde_json::Value,
}

impl Captures {
    /// Reconcile the already-admitted intent. Keep the manifest until the
    /// managed bytes and dump are gone. An uncertain effect stays retiring.
    pub async fn retire(
        &self,
        generation: Uuid,
        intent: &serde_json::Value,
    ) -> Result<VerifiedRetirement, Error> {
        tokio::time::timeout(CAPTURE_TIMEOUT, self.retire_inner(generation, intent))
            .await
            .map_err(|_| Error::Unproved)?
    }

    async fn retire_inner(
        &self,
        generation: Uuid,
        intent: &serde_json::Value,
    ) -> Result<VerifiedRetirement, Error> {
        let binding: RetirementBinding =
            serde_json::from_value(intent.clone()).map_err(|_| Error::Unproved)?;
        let row = binding.manifest;
        let source = row.source(generation, self.recovery.bucket())?;
        let run = RetirementRun {
            generation,
            receipt: format!("backup-trash:{}", binding.intent_id),
            intent,
        };
        let mut db = exclusive_effect(&self.primary, generation).await?;
        let (completed, next, objects) =
            start_retirement(&mut db, &run, &row, source.proof).await?;
        if completed {
            return Ok(VerifiedRetirement {
                generation,
                intent: intent.clone(),
            });
        }
        let objects = match objects {
            Some(objects) if next > objects => objects,
            expected => {
                self.retire_payload(&mut db, &run, &source, next, expected)
                    .await?
            }
        };
        if !(0..=MAX_CAPTURE_OBJECTS).contains(&objects) || !(0..=objects + 2).contains(&next) {
            return Err(Error::Unproved);
        }
        if next <= objects + 1 {
            self.retire_part(&mut db, &run, objects + 1, &source, objects)
                .await?;
        }
        self.recovery
            .finish_retirement(generation, &source.locator)
            .await?;
        let changed = sqlx::query(
            "UPDATE checklist.internal_receipts SET state='complete',revision=revision+1
             WHERE id=$1 AND (details->>'next')::bigint=$2 AND NOT details ? 'dispatch'",
        )
        .bind(&run.receipt)
        .bind(objects + 2)
        .execute(&mut *db)
        .await?
        .rows_affected();
        if changed != 1 {
            return Err(Error::Unproved);
        }
        Ok(VerifiedRetirement {
            generation,
            intent: intent.clone(),
        })
    }

    async fn retire_payload(
        &self,
        db: &mut PgConnection,
        run: &RetirementRun<'_>,
        manifest: &StoredObject,
        next: i64,
        expected_objects: Option<i64>,
    ) -> Result<i64, Error> {
        self.recovery.verify(manifest).await?;
        let mut input = BufReader::new(self.recovery.open_backup_file(&manifest.locator).await?);
        let generation = run.generation;
        let header: ManifestHeader =
            serde_json::from_slice(&read_line(&mut input).await?.ok_or(Error::Unproved)?)
                .map_err(|_| Error::Unproved)?;
        if header.generation != generation
            || header.format != "checklist-store-snapshot"
            || header.version != 1
            || !(0..=MAX_CAPTURE_OBJECTS).contains(&header.objects)
            || !(0..=header.objects).contains(&next)
            || expected_objects.is_some_and(|objects| header.objects != objects)
            || !header
                .database
                .locator
                .key()
                .starts_with(&format!("system/backups/{generation}/database/"))
        {
            return Err(Error::Unproved);
        }
        let mut prior = None;
        for ordinal in 0..header.objects {
            let line = read_line(&mut input).await?.ok_or(Error::Unproved)?;
            let part: ManifestObject =
                serde_json::from_slice(&line).map_err(|_| Error::Unproved)?;
            if prior.is_some_and(|id| id >= part.id)
                || part.backup.locator.key()
                    != format!("system/backups/{generation}/managed/{}", part.id)
            {
                return Err(Error::Unproved);
            }
            prior = Some(part.id);
            if ordinal >= next {
                self.retire_part(db, run, ordinal, &part.backup, header.objects)
                    .await?;
            }
        }
        if read_line(&mut input).await?.is_some() {
            return Err(Error::Unproved);
        }
        self.retire_part(db, run, header.objects, &header.database, header.objects)
            .await?;
        Ok(header.objects)
    }

    async fn retire_part(
        &self,
        db: &mut PgConnection,
        run: &RetirementRun<'_>,
        ordinal: i64,
        source: &StoredObject,
        objects: i64,
    ) -> Result<(), Error> {
        let mut tx = db.begin().await?;
        primary(&mut tx, self.incarnation).await?;
        lock(&mut tx).await?;
        let old:Option<String>=sqlx::query_scalar(
            "SELECT r.details->>'dispatch' FROM checklist.internal_receipts r
             JOIN checklist.backup_generations g ON g.id=r.subject_id
             WHERE r.id=$1 AND (r.details->>'next')::bigint=$2 AND g.state='retiring' AND g.retirement=$3
               AND NOT g.pinned AND g.upgrade_protection IS NULL
               AND NOT EXISTS(SELECT FROM checklist.backup_object_pins p WHERE p.backup_id=g.id AND p.released_at IS NULL)
               AND NOT EXISTS(SELECT FROM checklist.storage_holds h WHERE h.owner_reference_id=g.id
                                                         AND h.kind='restore_backup' AND h.state='active')
             FOR UPDATE OF g,r",
        ).bind(&run.receipt).bind(ordinal).bind(run.intent).fetch_optional(&mut *tx).await?.ok_or(Error::Unproved)?;
        if let Some(key) = old {
            if key != source.locator.key() {
                return Err(Error::Unproved);
            }
        } else {
            sqlx::query("UPDATE checklist.internal_receipts SET details=details||jsonb_build_object('dispatch',$2::text)
                         WHERE id=$1")
                .bind(&run.receipt).bind(source.locator.key()).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        if !self.recovery.absent(&source.locator).await? {
            self.recovery.verify(source).await?;
        }
        self.recovery.remove(&source.locator).await?;
        if !self.recovery.absent(&source.locator).await? {
            return Err(Error::Unproved);
        }
        // Keep the validated count with progress so replay can finish after the manifest is gone.
        sqlx::query(
            "UPDATE checklist.internal_receipts SET revision=revision+1,
             details=jsonb_build_object('next',$2::bigint,'object_count',$4::bigint)
             WHERE id=$1 AND details->>'dispatch'=$3",
        )
        .bind(&run.receipt)
        .bind(ordinal + 1)
        .bind(source.locator.key())
        .bind(objects)
        .execute(db)
        .await?;
        Ok(())
    }
}
async fn start_retirement(
    db: &mut PgConnection,
    run: &RetirementRun<'_>,
    row: &ManifestLocator,
    proof: FileProof,
) -> Result<(bool, i64, Option<i64>), Error> {
    sqlx::query(
            "INSERT INTO checklist.internal_receipts(id,family,revision,subject_id,state,created_at,details)
             SELECT $1,'backup_trash',1,g.id,'pending',clock_timestamp(),jsonb_build_object('next',0)
             FROM checklist.backup_generations g JOIN checklist.objects m ON m.id=g.manifest_object
             WHERE g.id=$2 AND g.state='retiring' AND g.retirement=$3 AND (m.id,m.revision)=($4,$5)
               AND m.object_key=$6 AND m.bucket=$7 AND m.sha256=$8 AND m.size=$9
             ON CONFLICT(id) DO NOTHING",
        ).bind(&run.receipt).bind(run.generation.to_string()).bind(run.intent).bind(row.object_id)
            .bind(row.object_revision).bind(&row.key).bind(&row.bucket).bind(proof.sha256.as_slice()).bind(row.size)
            .execute(&mut *db).await?.rows_affected();
    sqlx::query_as(
            "SELECT r.state='complete',(r.details->>'next')::bigint,
                    COALESCE((r.details->>'object_count')::bigint,g.object_count)
             FROM checklist.internal_receipts r
             JOIN checklist.backup_generations g ON g.id=r.subject_id AND g.state='retiring' AND g.retirement=$3
             WHERE r.id=$1 AND r.subject_id=$2 AND r.family='backup_trash'",
        ).bind(&run.receipt).bind(run.generation.to_string()).bind(run.intent).fetch_optional(&mut *db).await?.ok_or(Error::Changed)
}
