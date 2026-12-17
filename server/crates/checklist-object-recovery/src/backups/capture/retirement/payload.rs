use super::super::{Captures, Error, Locator, Res, manifest::*, unproved};
use super::{RETIRE_BATCH, RetireWindow, RetirementRun};
use checklist_object_delta::incremental::claim_unreferenced_sealed_objects;
use sqlx::PgConnection;
use tokio::io::AsyncBufReadExt;

impl Captures {
    pub(super) async fn retire_v1_payload(
        &self,
        db: &mut PgConnection,
        run: &RetirementRun<'_>,
        header: &ManifestHeader,
        input: &mut (impl AsyncBufReadExt + Unpin),
        next: i64,
    ) -> Res<i64> {
        let (mut line, mut prior) = (Vec::with_capacity(512), None);
        let mut win = RetireWindow { next, start: next, objects: header.objects, items: Vec::with_capacity(RETIRE_BATCH) };
        for ordinal in 0..header.objects {
            expect_line(input, &mut line).await?;
            let item = ManifestObject::parse(&line, header.version, run.generation, self.recovery.bucket(), &mut prior)?;
            self.push_retire_item(db, run, &mut win, (ordinal, item.backup.locator)).await?;
        }
        if read_line(input, &mut line).await? {
            return Err(Error::Unproved);
        }
        if !win.items.is_empty() {
            self.retire_batch(db, run, win.start, &win.items, win.objects).await?;
        }
        self.retire_batch(db, run, header.objects, std::slice::from_ref(&header.database.locator), header.objects).await?;
        Ok(header.objects)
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
        let keys = claim_unreferenced_sealed_objects(db, &gen_id, self.incarnation, expected.is_some()).await?;
        let total = i64::try_from(keys.len()).map_err(unproved)?;
        if !(0..=total).contains(&next) || expected.is_some_and(|n| total != n) {
            return Err(Error::Unproved);
        }
        let locators: Vec<Locator> = keys.iter().map(|k| self.recovery.locator(k)).collect::<Res<_>>()?;
        let start = usize::try_from(next).map_err(unproved)?;
        for (offset, chunk) in locators[start..].chunks(RETIRE_BATCH).enumerate() {
            self.retire_batch(db, run, next + (offset * RETIRE_BATCH) as i64, chunk, total).await?;
        }
        self.retire_batch(db, run, total, std::slice::from_ref(database), total).await?;
        Ok(total)
    }
}
