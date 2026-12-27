//! Byte-capped offset paging and scoped page query helpers (CL-921).

use crate::{RecordReply, RecordScope, format::json_bytes};
use checklist_store_activity::Cursor;
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::{
    FromRow, PgConnection, Postgres,
    postgres::{PgArguments, PgRow},
    query::QueryAs,
};

pub(crate) struct PageCursor<'a> {
    pub cursor: Cursor<'a>,
    pub offset: usize,
    pub limit: usize,
}

impl<'a> PageCursor<'a> {
    pub(crate) fn fetch_limit(&self) -> i64 {
        self.limit as i64 + 1
    }

    pub(crate) fn fetch_offset(&self) -> i64 {
        self.offset as i64
    }

    pub(crate) async fn fetch_tail<'q, O>(
        &self,
        db: &mut PgConnection,
        query: QueryAs<'q, Postgres, O, PgArguments>,
    ) -> Result<Vec<O>, Error>
    where
        O: for<'r> FromRow<'r, PgRow> + Send + Unpin,
    {
        Ok(query
            .bind(self.fetch_limit())
            .bind(self.fetch_offset())
            .fetch_all(&mut *db)
            .await?)
    }

    pub(crate) async fn fetch_scoped<'q, O>(
        &self,
        db: &mut PgConnection,
        query: QueryAs<'q, Postgres, O, PgArguments>,
        scope: &RecordScope<'q>,
        with_agents: bool,
    ) -> Result<Vec<O>, Error>
    where
        O: for<'r> FromRow<'r, PgRow> + Send + Unpin,
    {
        let mut bound = query.bind(scope.project).bind(scope.object);
        if with_agents {
            bound = bound.bind(scope.can_read_agents);
        }
        self.fetch_tail(db, bound).await
    }

    pub(crate) fn finish<R>(
        &self,
        scope: &RecordScope<'_>,
        rows: Vec<R>,
        map: impl FnMut(R) -> Value,
        etags: Option<(&str, &str)>,
    ) -> Result<RecordReply, Error> {
        let projected: Vec<Value> = rows.into_iter().map(map).collect();
        self.finish_values(scope, &projected, etags)
    }

    pub(crate) fn finish_values(
        &self,
        scope: &RecordScope<'_>,
        rows: &[Value],
        etags: Option<(&str, &str)>,
    ) -> Result<RecordReply, Error> {
        let (data, has_more) = self.fit(scope, rows)?;
        let etag = etags
            .filter(|_| scope.kind.cacheable(scope.query))
            .map(|(plain, bucketed)| if has_more { bucketed } else { plain }.to_owned());
        RecordReply::json(scope, data, etag)
    }

    fn fit(&self, scope: &RecordScope<'_>, rows: &[Value]) -> Result<(Value, bool), Error> {
        let cap = scope.kind.byte_limit(scope.query);
        let make = |count: usize, next: Option<String>| {
            json!({
                "schema_version": 1,
                "project_id": scope.project,
                "parent_id": scope.object,
                "rows": &rows[..count],
                "has_more": next.is_some(),
                "next_cursor": next,
            })
        };
        let full = json_bytes(&json!({"data": make(0, None)}))?;
        if rows.is_empty() {
            return (full <= cap)
                .then(|| (make(0, None), false))
                .ok_or(Error::ResultTooLarge);
        }
        let sample = self.cursor.seal_stable(self.offset as i64)?;
        let continued = json_bytes(&json!({"data": make(0, Some(sample))}))?;
        let fitting = fitting_prefix(rows, self.limit, cap, (full, continued))?;
        if fitting == 0 {
            return Err(Error::ResultTooLarge);
        }
        let next = (fitting < rows.len())
            .then(|| self.cursor.seal_stable((self.offset + fitting) as i64))
            .transpose()?;
        let has_more = next.is_some();
        Ok((make(fitting, next), has_more))
    }
}

pub(crate) fn open_offset(cursor: &Cursor<'_>, raw: Option<&str>) -> Result<usize, Error> {
    let offset = raw
        .map(|token| cursor.open(token))
        .transpose()?
        .unwrap_or(0);
    usize::try_from(offset).map_err(|_| Error::CursorReset)
}

fn fitting_prefix(
    rows: &[Value],
    limit: usize,
    cap: usize,
    frames: (usize, usize),
) -> Result<usize, Error> {
    let (mut used, mut fit) = (0usize, 0usize);
    for (idx, row) in rows.iter().take(limit).enumerate() {
        used += json_bytes(row)? + usize::from(idx > 0);
        let frame = if idx + 1 < rows.len() {
            frames.1
        } else {
            frames.0
        };
        if used + frame <= cap {
            fit = idx + 1;
        }
    }
    Ok(fit)
}
