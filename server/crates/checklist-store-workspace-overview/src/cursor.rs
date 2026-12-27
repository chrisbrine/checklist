use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;

/// Project access owns the authenticated channel, installation and grant binding.
pub trait OverviewCursorCodec: Sync {
    fn open(&self, query: &Value, now: i64, token: &str) -> Result<Vec<u8>, Error>;
    fn seal(&self, query: &Value, now: i64, payload: &[u8]) -> Result<String, Error>;
}

pub(crate) struct Window<'a> {
    pub(crate) codec: &'a dyn OverviewCursorCodec,
    pub(crate) now: i64,
    pub(crate) query: Value,
}

pub(crate) async fn snapshot_now(db: &mut PgConnection) -> Result<i64, Error> {
    Ok(
        sqlx::query_scalar("SELECT extract(epoch from statement_timestamp())::bigint")
            .fetch_one(db)
            .await?,
    )
}

impl Window<'_> {
    pub(crate) fn open(&self, token: Option<&str>) -> Result<(i64, Option<String>), Error> {
        let Some(token) = token else {
            return Ok((0, None));
        };
        let bytes = self.codec.open(&self.query, self.now, token)?;
        let (offset, basis): (i64, String) =
            serde_json::from_slice(&bytes).map_err(|_| Error::CursorReset)?;
        if offset < 0 {
            return Err(Error::CursorReset);
        }
        Ok((offset, Some(basis)))
    }

    pub(crate) fn seal(&self, offset: i64, basis: &str) -> Result<String, Error> {
        let payload = serde_json::to_vec(&json!([offset, basis])).map_err(|_| Error::Conflict)?;
        self.codec.seal(&self.query, self.now, &payload)
    }

    pub(crate) fn links(
        &self,
        position: (i64, Option<String>),
        limit: i64,
        emitted: usize,
        total: i64,
        basis: &str,
    ) -> Result<(Option<String>, Option<String>), Error> {
        let (offset, observed) = position;
        if observed.is_some_and(|prior| prior != basis) || (offset > 0 && emitted == 0) {
            return Err(Error::CursorReset);
        }
        let end = offset + emitted as i64;
        let next = (end < total).then(|| self.seal(end, basis)).transpose()?;
        let previous = (offset > 0)
            .then(|| self.seal((offset - limit).max(0), basis))
            .transpose()?;
        Ok((next, previous))
    }
}
