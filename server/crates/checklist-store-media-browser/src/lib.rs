//! Batched browser and owner-web Media review read projections (CL-893).

mod draft_readiness;
mod examples;
mod examples_manifests;
mod examples_project;
mod examples_verify;
mod fence;
mod header;
mod header_result;
mod item_detail;
mod items;
mod items_advice;
mod items_counts;
mod items_files;
mod items_hydrate;
mod items_texts;
mod rounds;
mod schema;
mod types;

pub(crate) use schema::{
    build_media_task, clip_chars, default_label, extract_fields, extract_layout, extract_slots,
    slot_label, truncate_chars, value_to_media_value,
};

use checklist_domain::protocol::{ReadKind, ReadQuery};
use checklist_store_activity::{Cursor, CursorKey};
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;

pub struct MediaScope<'a> {
    pub kind: ReadKind,
    pub project: &'a str,
    pub round: Option<&'a str>,
    pub item: Option<&'a str>,
    pub query: &'a ReadQuery,
    pub can_read_tickets: bool,
}

pub struct MediaReply {
    pub body: Value,
    pub etag: Option<String>,
    pub not_modified: bool,
}

impl MediaReply {
    pub(crate) fn not_modified(etag: String) -> Self {
        Self {
            body: Value::Null,
            etag: Some(etag),
            not_modified: true,
        }
    }

    pub(crate) fn json(
        scope: &MediaScope<'_>,
        data: Value,
        etag: Option<String>,
    ) -> Result<Self, Error> {
        let wrapped = json!({"data": data});
        if json_bytes(&wrapped)? > scope.kind.byte_limit(scope.query) {
            return Err(Error::ResultTooLarge);
        }
        Ok(Self {
            body: wrapped,
            etag,
            not_modified: false,
        })
    }
}

pub fn is_media_kind(kind: ReadKind) -> bool {
    matches!(
        kind,
        ReadKind::MediaTypes
            | ReadKind::MediaRounds
            | ReadKind::MediaRoundHeader
            | ReadKind::MediaItems
            | ReadKind::MediaItemCounts
            | ReadKind::MediaItemRead
            | ReadKind::MediaExamples
    )
}

impl MediaScope<'_> {
    pub(crate) fn round_id(&self) -> Result<&str, Error> {
        self.round.ok_or(Error::InvalidInput)
    }

    pub(crate) fn item_id(&self) -> Result<&str, Error> {
        self.item.ok_or(Error::InvalidInput)
    }
}

pub async fn read(
    db: &mut PgConnection,
    scope: &MediaScope<'_>,
    key: &CursorKey,
    binding: &Value,
    validator: Option<&str>,
) -> Result<MediaReply, Error> {
    if !is_media_kind(scope.kind) {
        return Err(Error::InvalidInput);
    }
    let prep = match fence::prepare_read(db, scope, key, binding, validator).await? {
        fence::Gate::NotModified(reply) => return Ok(reply),
        fence::Gate::Continue(prep) => prep,
    };
    dispatch(db, scope, &prep).await
}

async fn dispatch(
    db: &mut PgConnection,
    scope: &MediaScope<'_>,
    prep: &fence::PreparedRead<'_>,
) -> Result<MediaReply, Error> {
    use ReadKind::*;
    match scope.kind {
        MediaTypes => types::read(db, scope, prep, prep.page_window(scope)?).await,
        MediaRounds => rounds::read(db, scope, prep).await,
        _ => dispatch_round(db, scope, scope.round_id()?, prep).await,
    }
}

async fn dispatch_round(
    db: &mut PgConnection,
    scope: &MediaScope<'_>,
    round_id: &str,
    prep: &fence::PreparedRead<'_>,
) -> Result<MediaReply, Error> {
    use ReadKind::*;
    match scope.kind {
        MediaRoundHeader => header::read(db, scope, round_id, prep).await,
        MediaItems => items::read_page(db, scope, round_id, prep).await,
        MediaItemCounts => items_counts::read_counts(db, scope, round_id, prep).await,
        MediaItemRead => item_detail::read(db, scope, round_id, scope.item_id()?, prep).await,
        MediaExamples => examples::read(db, scope, prep).await,
        _ => Err(Error::InvalidInput),
    }
}

pub fn json_bytes(value: &Value) -> Result<usize, Error> {
    let mut count = ByteCount(0);
    serde_json::to_writer(&mut count, value).map_err(|_| Error::Conflict)?;
    Ok(count.0)
}

struct ByteCount(usize);

impl std::io::Write for ByteCount {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 += bytes.len();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn page_envelope(
    scope: &MediaScope<'_>,
    metadata: &Value,
    rows: &[Value],
    next: Option<String>,
) -> Value {
    let mut env = metadata.clone();
    env["schema_version"] = json!(1);
    env["project_id"] = json!(scope.project);
    env["parent_id"] = json!(scope.round);
    env["rows"] = json!(rows);
    env["has_more"] = json!(next.is_some());
    env["next_cursor"] = json!(next);
    env
}

fn fit_page(
    scope: &MediaScope<'_>,
    limit: usize,
    rows: &[Value],
    metadata: &Value,
    sample_cursor: impl FnOnce() -> Result<String, Error>,
    next_cursor: impl FnOnce(usize) -> Result<String, Error>,
) -> Result<(Value, bool), Error> {
    let cap = scope.kind.byte_limit(scope.query);
    let full = json_bytes(&json!({"data": page_envelope(scope, metadata, &[], None)}))?;
    if rows.is_empty() {
        return (full <= cap)
            .then(|| (page_envelope(scope, metadata, &[], None), false))
            .ok_or(Error::ResultTooLarge);
    }
    let sample = sample_cursor()?;
    let continued =
        json_bytes(&json!({"data": page_envelope(scope, metadata, &[], Some(sample))}))?;
    let fitting = count_fitting_rows(rows, limit, cap, full, continued)?;
    if fitting == 0 {
        return Err(Error::ResultTooLarge);
    }
    let next = (fitting < rows.len())
        .then(|| next_cursor(fitting))
        .transpose()?;
    let has_more = next.is_some();
    Ok((
        page_envelope(scope, metadata, &rows[..fitting], next),
        has_more,
    ))
}

pub(crate) fn fit_offset_page(
    scope: &MediaScope<'_>,
    cursor: &Cursor<'_>,
    offset: usize,
    limit: usize,
    rows: &[Value],
    metadata: &Value,
) -> Result<(Value, bool), Error> {
    fit_page(
        scope,
        limit,
        rows,
        metadata,
        || cursor.seal_stable(offset as i64),
        |fitting| cursor.seal_stable((offset + fitting) as i64),
    )
}

pub(crate) fn fit_keyset_page(
    scope: &MediaScope<'_>,
    cursor: &Cursor<'_>,
    limit: usize,
    rows: &[Value],
    keys: &[Vec<u8>],
    metadata: &Value,
) -> Result<(Value, bool), Error> {
    fit_page(
        scope,
        limit,
        rows,
        metadata,
        || {
            let widest = keys
                .iter()
                .take(limit)
                .max_by_key(|k| k.len())
                .ok_or(Error::Conflict)?;
            cursor.seal_stable_payload(widest)
        },
        |fitting| {
            let last = keys.get(fitting - 1).ok_or(Error::Conflict)?;
            cursor.seal_stable_payload(last)
        },
    )
}

fn count_fitting_rows(
    rows: &[Value],
    limit: usize,
    cap: usize,
    full: usize,
    continued: usize,
) -> Result<usize, Error> {
    let mut line_bytes = 0usize;
    let mut fitting = 0usize;
    for (idx, row) in rows.iter().take(limit).enumerate() {
        line_bytes += json_bytes(row)? + usize::from(idx > 0);
        let overhead = if idx + 1 < rows.len() {
            continued
        } else {
            full
        };
        if line_bytes + overhead <= cap {
            fitting = idx + 1;
        }
    }
    Ok(fitting)
}
