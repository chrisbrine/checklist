use super::super::FileProof;
use super::{
    CAPTURE_TIMEOUT, Captures, Error, ExplicitEffect, Locator, MANIFEST_BUFFER_BYTES,
    MAX_CAPTURE_OBJECTS, Res, StoredObject, acquire_effect_within, lock,
    manifest::{ManifestHeader, expect_line},
    primary, unproved,
};
use checklist_object_delta::incremental::verify_retire_batch_unreferenced;
use serde::Deserialize;
use serde_json::Value;
use sqlx::{Connection, PgConnection};
use std::time::Duration;
use tokio::{io::BufReader, time::Instant};
use uuid::Uuid;

mod payload;
mod receipt;
use receipt::{dispatch_token, fetch_dispatch, start_retirement};

const RETIRE_BATCH: usize = 128;

/// The private worker constructs this only after all exact moves have been
/// reconciled. The terminal callback passes it to the 3Hb tombstone writer.
pub struct VerifiedRetirement {
    generation: Uuid,
    intent: Value,
}

impl VerifiedRetirement {
    fn new(generation: Uuid, intent: &Value) -> Self {
        let intent = intent.clone();
        Self { generation, intent }
    }
    pub fn into_binding(self) -> (Uuid, Value) {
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
    fn source(&self, generation: Uuid, bucket: &str) -> Res<StoredObject> {
        let key = format!("system/backups/{generation}/manifest/{}", self.object_id);
        if self.provider_version.is_some()
            || self.object_revision < 1
            || self.bucket != bucket
            || self.key != key
        {
            return Err(Error::Unproved);
        }
        let proof = FileProof {
            bytes: self.size.try_into().map_err(unproved)?,
            sha256: crate::versions::hash_bytes(&self.sha256).map_err(unproved)?,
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
    intent: &'a Value,
}

struct RetireWindow {
    next: i64,
    start: i64,
    objects: i64,
    items: Vec<Locator>,
}

impl Captures {
    /// Reconcile the already-admitted intent. Keep the manifest until the
    /// managed bytes and dump are gone. An uncertain effect stays retiring.
    pub async fn retire(&self, gen_id: Uuid, intent: &Value) -> Res<VerifiedRetirement> {
        self.retire_within(gen_id, intent, CAPTURE_TIMEOUT).await
    }

    pub(super) async fn retire_within(
        &self,
        generation: Uuid,
        intent: &Value,
        budget: Duration,
    ) -> Res<VerifiedRetirement> {
        let deadline = Instant::now() + budget;
        let binding: RetirementBinding =
            serde_json::from_value(intent.clone()).map_err(unproved)?;
        let source = binding.manifest.source(generation, self.recovery.bucket())?;
        let receipt = format!("backup-trash:{}", binding.intent_id);
        let run = RetirementRun { generation, receipt, intent };
        let mut db = ExplicitEffect::new(
            acquire_effect_within(&self.primary, generation, deadline, Error::Unproved).await?,
        );
        let work = Box::pin(self.retire_inner(db.conn_mut()?, &run, &binding.manifest, &source));
        let result = tokio::time::timeout_at(deadline, work)
            .await
            .map_err(unproved)
            .and_then(|res| res);
        db.release().await;
        result.map(|()| VerifiedRetirement::new(generation, intent))
    }

    async fn retire_inner(
        &self,
        db: &mut PgConnection,
        run: &RetirementRun<'_>,
        manifest: &ManifestLocator,
        source: &StoredObject,
    ) -> Res<()> {
        let Some(objects) = Box::pin(self.retire_steps(db, run, manifest, source)).await? else {
            return Ok(());
        };
        let rows = sqlx::query(
            "UPDATE checklist.internal_receipts SET state='complete',revision=revision+1
             WHERE id=$1 AND (details->>'next')::bigint=$2 AND NOT details ? 'dispatch'",
        )
        .bind(&run.receipt)
        .bind(objects + 2)
        .execute(&mut *db)
        .await?;
        (rows.rows_affected() == 1).then_some(()).ok_or(Error::Unproved)
    }

    async fn retire_steps(
        &self,
        db: &mut PgConnection,
        run: &RetirementRun<'_>,
        manifest: &ManifestLocator,
        source: &StoredObject,
    ) -> Res<Option<i64>> {
        let (done, next, objects) = start_retirement(db, run, manifest, source.proof).await?;
        if done {
            return Ok(None);
        }
        let objects = match objects {
            Some(count) if next > count => count,
            expected => self.retire_payload(db, run, source, next, expected).await?,
        };
        if !(0..=MAX_CAPTURE_OBJECTS).contains(&objects) || !(0..=objects + 2).contains(&next) {
            return Err(Error::Unproved);
        }
        if next <= objects + 1 {
            let one = std::slice::from_ref(&source.locator);
            self.retire_batch(db, run, objects + 1, one, objects).await?;
        }
        self.recovery.finish_retirement(run.generation, &source.locator).await?;
        Ok(Some(objects))
    }

    async fn retire_payload(
        &self,
        db: &mut PgConnection,
        run: &RetirementRun<'_>,
        manifest: &StoredObject,
        next: i64,
        expected: Option<i64>,
    ) -> Res<i64> {
        self.recovery.verify(manifest).await?;
        let file = self.recovery.open_backup_file(&manifest.locator).await?;
        let mut input = BufReader::with_capacity(MANIFEST_BUFFER_BYTES, file);
        let mut line = Vec::with_capacity(512);
        expect_line(&mut input, &mut line).await?;
        let header = ManifestHeader::parse(&line, run.generation, MAX_CAPTURE_OBJECTS)?;
        if header.database.locator.bucket() != self.recovery.bucket() {
            return Err(Error::Unproved);
        }
        if header.version == 2 {
            let db_loc = &header.database.locator;
            return self.retire_incremental_payload(db, run, db_loc, next, expected).await;
        }
        if !(0..=header.objects).contains(&next) || expected.is_some_and(|n| header.objects != n) {
            return Err(Error::Unproved);
        }
        self.retire_v1_payload(db, run, &header, &mut input, next).await
    }

    async fn push_retire_item(
        &self,
        db: &mut PgConnection,
        run: &RetirementRun<'_>,
        win: &mut RetireWindow,
        (ordinal, loc): (i64, Locator),
    ) -> Res<()> {
        if ordinal < win.next {
            return Ok(());
        }
        if win.items.is_empty() {
            win.start = ordinal;
        }
        win.items.push(loc);
        if win.items.len() == RETIRE_BATCH {
            self.retire_batch(db, run, win.start, &win.items, win.objects).await?;
            win.items.clear();
        }
        Ok(())
    }

    async fn retire_batch(
        &self,
        db: &mut PgConnection,
        run: &RetirementRun<'_>,
        mut start: i64,
        mut rest: &[Locator],
        objects: i64,
    ) -> Res<()> {
        while !rest.is_empty() {
            let (count, expected) = self.claim_retire_batch(db, run, start, rest).await?;
            self.recovery.remove_backup_batch(&rest[..count]).await?;
            // Keep the validated count with progress so replay can finish after the manifest is gone.
            let changed = sqlx::query(
                "UPDATE checklist.internal_receipts SET revision=revision+1,
                 details=(details - 'dispatch') || jsonb_build_object('next',$2::bigint,'object_count',$4::bigint)
                 WHERE id=$1 AND details->>'dispatch'=$3",
            )
            .bind(&run.receipt)
            .bind(start + count as i64)
            .bind(&expected)
            .bind(objects)
            .execute(&mut *db)
            .await?
            .rows_affected();
            (changed == 1).then_some(()).ok_or(Error::Unproved)?;
            (start, rest) = (start + count as i64, &rest[count..]);
        }
        Ok(())
    }

    async fn claim_retire_batch(
        &self,
        db: &mut PgConnection,
        run: &RetirementRun<'_>,
        start: i64,
        locators: &[Locator],
    ) -> Res<(usize, String)> {
        let token = dispatch_token(start, locators);
        let mut tx = db.begin().await?;
        primary(&mut tx, self.incarnation).await?;
        lock(&mut tx).await?;
        verify_retire_batch_unreferenced(&mut tx, &run.generation.to_string(), locators).await?;
        let old = fetch_dispatch(&mut tx, run, start).await?;
        let claimed = record_dispatch(&mut tx, run, old, locators, token).await?;
        tx.commit().await?;
        Ok(claimed)
    }
}

async fn record_dispatch(
    tx: &mut PgConnection,
    run: &RetirementRun<'_>,
    old: Option<String>,
    locators: &[Locator],
    token: String,
) -> Res<(usize, String)> {
    match old {
        Some(key) if key == token => Ok((locators.len(), token)),
        Some(key) if key == locators[0].key() => Ok((1, key)),
        Some(_) => Err(Error::Unproved),
        None => {
            sqlx::query(
                "UPDATE checklist.internal_receipts
                 SET details=details||jsonb_build_object('dispatch',$2::text) WHERE id=$1",
            )
            .bind(&run.receipt)
            .bind(&token)
            .execute(tx)
            .await?;
            Ok((locators.len(), token))
        }
    }
}
