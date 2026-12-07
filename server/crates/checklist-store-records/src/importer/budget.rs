use super::{Error, Importer, Result};
use sqlx::PgConnection;

impl Importer {
    pub(super) fn first_pass_budget(&self) -> Result<i64> {
        self.bundle
            .inventory()
            .first_pass_charge(self.bundle.manifest_bytes, &self.bundle.managed_charge)
            .map_err(Into::into)
    }

    pub(super) fn projection_charge(&self) -> Result<i64> {
        self.bundle
            .inventory()
            .projection_charge(&self.bundle.managed_charge)
            .map_err(Into::into)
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
