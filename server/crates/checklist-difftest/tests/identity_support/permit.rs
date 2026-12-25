use checklist_store_admission::{Access, Authorize, Caller, Scope};
use checklist_store_core::Error;
use sqlx::PgConnection;

pub(crate) struct Permit;

impl Authorize for Permit {
    async fn authorize(
        &self,
        _: &mut PgConnection,
        _: Caller<'_>,
        _: Scope<'_>,
        _: Access<'_>,
    ) -> Result<(), Error> {
        Ok(())
    }
}
