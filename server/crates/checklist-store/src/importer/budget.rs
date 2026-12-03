use super::{Error, Importer, Result, bundle::Blob};
use sqlx::PgConnection;

pub(super) const NAMESPACE_BYTES: i64 = 64 * 1024;

impl Importer {
    pub(super) fn first_pass_budget(&self) -> Result<i64> {
        let mut planned = add(
            add(self.bundle.manifest_bytes, NAMESPACE_BYTES)?,
            self.projection_charge()?,
        )?;
        for blob in self.bundle.files.values() {
            planned = add(
                planned,
                if blob.path.starts_with("managed/") {
                    object_charge(blob.bytes()?)?
                } else {
                    stream_charge(blob)?
                },
            )?;
        }
        for entry in &self.bundle.managed {
            if entry.state == "captured" && entry.source.family != "metadata" {
                let bytes = super::bundle::decimal(
                    entry
                        .bytes
                        .as_deref()
                        .ok_or(Error::Invalid("managed object size"))?,
                )?;
                planned = add(planned, object_charge(bytes)?)?;
            }
        }
        Ok(planned)
    }

    pub(super) fn projection_charge(&self) -> Result<i64> {
        let mut charge = cost(0, 1, self.bundle.managed.len() as i64, 4096)?;
        for blob in self
            .bundle
            .files
            .values()
            .filter(|blob| !blob.path.starts_with("managed/"))
        {
            charge = add(charge, cost(blob.bytes()?, 8, blob.record_count, 4096)?)?;
        }
        Ok(charge)
    }

    pub(super) async fn reserve(&self, db: &mut PgConnection, bytes: i64) -> Result<()> {
        let result = sqlx::query(
            "UPDATE checklist.move_import SET reserved_bytes=reserved_bytes+$1
             WHERE $1 < staging_budget-reserved_bytes",
        )
        .bind(bytes)
        .execute(db)
        .await?;
        if result.rows_affected() != 1 {
            return Err(Error::StagingBudget);
        }
        Ok(())
    }
}

pub(super) fn stream_charge(blob: &Blob) -> Result<i64> {
    cost(blob.bytes()?, 4, blob.record_count, 1024)
}

pub(super) fn object_charge(bytes: i64) -> Result<i64> {
    cost(bytes, 1, bytes / (8 * 1024 * 1024) + 1, 4096)
}

// Reserve for rows, indexes, spill and WAL as well as logical payloads. Retain
// every attempted write's charge, including aborted COPY or multipart writes.
fn cost(bytes: i64, copies: i64, count: i64, per_item: i64) -> Result<i64> {
    let payload = bytes.checked_mul(copies).ok_or(Error::StagingBudget)?;
    let overhead = count.checked_mul(per_item).ok_or(Error::StagingBudget)?;
    add(add(payload, overhead)?, 64 * 1024)
}

fn add(left: i64, right: i64) -> Result<i64> {
    left.checked_add(right).ok_or(Error::StagingBudget)
}
