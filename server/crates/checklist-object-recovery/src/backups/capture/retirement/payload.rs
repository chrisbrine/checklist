use super::super::{Captures, Error, Locator, Res, manifest::*, unproved};
use super::{RETIRE_BATCH, RetirementRun};
use checklist_object_delta::{
    incremental::claim_unreferenced_sealed_objects,
    verified_reader::{VerifiedReader, finish_verified},
};
use sqlx::PgConnection;
use tokio::io::{AsyncRead, BufReader};
use uuid::Uuid;

impl Captures {
    pub(super) async fn retire_v1_payload<R: AsyncRead + Unpin>(
        &self,
        db: &mut PgConnection,
        run: &RetirementRun<'_>,
        header: &ManifestHeader,
        input: BufReader<VerifiedReader<R>>,
        next: i64,
    ) -> Res<i64> {
        let ids = self
            .collect_verified_v1_ids(run.generation, header, input, next)
            .await?;
        let prefix = format!("system/backups/{}/managed/", run.generation);
        let locators: Vec<Locator> = ids
            .iter()
            .map(|id| self.recovery.locator(&format!("{prefix}{id}")))
            .collect::<Res<_>>()?;
        for (idx, chunk) in locators.chunks(RETIRE_BATCH).enumerate() {
            let start = next + (idx * RETIRE_BATCH) as i64;
            self.retire_batch(db, run, start, chunk, header.objects)
                .await?;
        }
        let db_loc = std::slice::from_ref(&header.database.locator);
        self.retire_batch(db, run, header.objects, db_loc, header.objects)
            .await?;
        Ok(header.objects)
    }

    async fn collect_verified_v1_ids<R: AsyncRead + Unpin>(
        &self,
        generation: Uuid,
        header: &ManifestHeader,
        mut input: BufReader<VerifiedReader<R>>,
        next: i64,
    ) -> Res<Vec<Uuid>> {
        let (mut line, mut prior) = (Vec::with_capacity(512), None);
        let remaining = usize::try_from(header.objects - next).map_err(unproved)?;
        let mut pending_ids = Vec::with_capacity(remaining.min(4096));
        for ordinal in 0..header.objects {
            expect_line(&mut input, &mut line).await?;
            let item = ManifestObject::parse(
                &line,
                header.version,
                generation,
                self.recovery.bucket(),
                &mut prior,
            )?;
            pending_ids.extend((ordinal >= next).then_some(item.id));
        }
        if read_line(&mut input, &mut line).await? {
            return Err(Error::Unproved);
        }
        finish_verified(input).await?;
        Ok(pending_ids)
    }

    pub(super) async fn retire_incremental_payload(
        &self,
        db: &mut PgConnection,
        run: &RetirementRun<'_>,
        database: &Locator,
        next: i64,
        expected: Option<i64>,
    ) -> Res<i64> {
        let gen_id = run.generation.to_string();
        let keys =
            claim_unreferenced_sealed_objects(db, &gen_id, &run.receipt, self.incarnation).await?;
        let total = i64::try_from(keys.len()).map_err(unproved)?;
        if !(0..=total).contains(&next) || expected.is_some_and(|n| total != n) {
            return Err(Error::Unproved);
        }
        let locators: Vec<Locator> = keys
            .iter()
            .map(|k| self.recovery.locator(k))
            .collect::<Res<_>>()?;
        let start = usize::try_from(next).map_err(unproved)?;
        for (offset, chunk) in locators[start..].chunks(RETIRE_BATCH).enumerate() {
            self.retire_batch(db, run, next + (offset * RETIRE_BATCH) as i64, chunk, total)
                .await?;
        }
        let db_loc = std::slice::from_ref(database);
        self.retire_batch(db, run, total, db_loc, total).await?;
        Ok(total)
    }
}
