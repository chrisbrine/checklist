use crate::{MediaReply, MediaScope};
use checklist_domain::protocol::ReadKind;
use checklist_store_activity::{Cursor, CursorKey};
use checklist_store_core::{Error, validator_tag};
use serde_json::{Value, json};
use sqlx::PgConnection;

const MEDIA_FENCE_FAMILIES: &[&str] = &[
    "media_round",
    "media_item",
    "media_review_type",
    "media_review_context",
    "media_intake",
    "project",
    "import_receipt",
];

pub(crate) struct MediaFence<'a> {
    pub cursor: Cursor<'a>,
    pub state: Value,
    pub bucket: i64,
    pub now: i64,
    pub cursor_seq: i64,
    pub epoch: i64,
}

pub(crate) struct PreparedRead<'a> {
    pub fence: MediaFence<'a>,
    pub plain: String,
    pub bucketed: String,
    key: &'a CursorKey,
    binding: Value,
}

impl<'a> PreparedRead<'a> {
    pub(crate) fn page_window(&self, scope: &MediaScope<'_>) -> Result<(usize, usize), Error> {
        let offset = open_offset(&self.fence.cursor, scope.query.get("cursor"))?;
        Ok((offset, scope.query.limit(25)))
    }

    pub(crate) fn items_window(&self, scope: &MediaScope<'_>) -> Result<(i64, usize), Error> {
        let limit = scope.query.limit(25);
        let Some(token) = scope.query.get("cursor") else {
            return Ok((0, limit));
        };
        let bytes = self.fence.cursor.open_payload(token)?;
        let (pos, id): (i64, String) =
            serde_json::from_slice(&bytes).map_err(|_| Error::CursorReset)?;
        if pos <= 0 || id.is_empty() {
            return Err(Error::CursorReset);
        }
        Ok((pos, limit))
    }

    pub(crate) fn finish_page(
        &self,
        scope: &MediaScope<'_>,
        (offset, limit): (usize, usize),
        rows: &[Value],
        meta: &Value,
    ) -> Result<MediaReply, Error> {
        let (data, has_more) =
            crate::fit_offset_page(scope, &self.fence.cursor, offset, limit, rows, meta)?;
        let etag = if has_more {
            &self.bucketed
        } else {
            &self.plain
        };
        MediaReply::json(scope, data, Some(etag.clone()))
    }

    pub(crate) fn finish_keyset_page(
        &self,
        scope: &MediaScope<'_>,
        limit: usize,
        rows: &[Value],
        keys: &[Vec<u8>],
        meta: &Value,
    ) -> Result<MediaReply, Error> {
        let (data, has_more) =
            crate::fit_keyset_page(scope, &self.fence.cursor, limit, rows, keys, meta)?;
        let etag = if has_more {
            &self.bucketed
        } else {
            &self.plain
        };
        MediaReply::json(scope, data, Some(etag.clone()))
    }

    pub(crate) fn list_cursor(
        &self,
        scope: &MediaScope<'_>,
        domain: &'static str,
    ) -> Result<Cursor<'a>, Error> {
        let normalized = json!([
            scope.kind,
            scope.project,
            scope.round,
            self.fence.cursor_seq,
            self.fence.epoch
        ]);
        Cursor::new(self.key, self.fence.now, domain, &self.binding, &normalized)
    }
}

pub(crate) enum Gate<'a> {
    NotModified(MediaReply),
    Continue(PreparedRead<'a>),
}

pub(crate) async fn prepare_read<'a>(
    db: &mut PgConnection,
    scope: &MediaScope<'_>,
    key: &'a CursorKey,
    binding: &Value,
    validator: Option<&str>,
) -> Result<Gate<'a>, Error> {
    let fence = load_fence(db, scope, key, binding).await?;
    let selector = selector_value(scope);
    let plain = validator_tag(binding, &selector, &fence.state, None)?;
    let key_fp = key.fingerprint()?;
    let bucketed = validator_tag(
        binding,
        &selector,
        &fence.state,
        Some((fence.bucket, &key_fp)),
    )?;
    if let Some(given) = validator
        && (given == plain || given == bucketed)
    {
        return Ok(Gate::NotModified(MediaReply::not_modified(
            given.to_owned(),
        )));
    }
    Ok(Gate::Continue(PreparedRead {
        fence,
        plain,
        bucketed,
        key,
        binding: binding.clone(),
    }))
}

pub(crate) fn open_offset(cursor: &Cursor<'_>, raw: Option<&str>) -> Result<usize, Error> {
    let offset = raw.map(|c| cursor.open(c)).transpose()?.unwrap_or(0);
    usize::try_from(offset).map_err(|_| Error::CursorReset)
}

pub(crate) async fn load_fence<'a>(
    db: &mut PgConnection,
    scope: &MediaScope<'_>,
    key: &'a CursorKey,
    binding: &Value,
) -> Result<MediaFence<'a>, Error> {
    let (cursor_seq, validator_seq, event_count, epoch, now): (i64, i64, i64, i64, i64) =
        sqlx::query_as(include_str!("sql/fence.sql"))
            .bind(scope.project)
            .bind(MEDIA_FENCE_FAMILIES)
            .fetch_one(&mut *db)
            .await?;
    let tickets_fp = ticket_fingerprint(db, scope).await?;
    let normalized = json!([
        scope.kind,
        scope.project,
        scope.round,
        scope.item,
        scope.query.without_cursor(),
        cursor_seq,
        epoch
    ]);
    let state = json!([cursor_seq, validator_seq, event_count, epoch, tickets_fp]);
    Ok(MediaFence {
        cursor: Cursor::new(key, now, "browser-media-v1", binding, &normalized)?,
        state,
        bucket: now.div_euclid(3600),
        now,
        cursor_seq,
        epoch,
    })
}

fn selector_value(scope: &MediaScope<'_>) -> Value {
    json!([
        scope.kind,
        scope.project,
        scope.round,
        scope.item,
        scope.query
    ])
}

async fn ticket_fingerprint(db: &mut PgConnection, scope: &MediaScope<'_>) -> Result<Value, Error> {
    if !scope.can_read_tickets {
        return Ok(Value::Null);
    }
    let row = match scope.kind {
        ReadKind::MediaRounds => {
            sqlx::query_as::<_, (String, Value)>(include_str!("sql/tickets_rounds.sql"))
                .bind(scope.project)
                .fetch_optional(&mut *db)
                .await?
        }
        ReadKind::MediaRoundHeader => {
            query_round_fp(db, include_str!("sql/tickets_header.sql"), scope).await?
        }
        ReadKind::MediaItems => {
            query_round_fp(db, include_str!("sql/tickets_items.sql"), scope).await?
        }
        ReadKind::MediaItemRead => query_item_fp(db, scope).await?,
        _ => return Ok(Value::Null),
    };
    Ok(row.map_or(Value::Null, |(tax, tickets)| json!([tax, tickets])))
}

async fn query_round_fp(
    db: &mut PgConnection,
    sql: &'static str,
    scope: &MediaScope<'_>,
) -> Result<Option<(String, Value)>, Error> {
    let round = scope.round.ok_or(Error::InvalidInput)?;
    Ok(sqlx::query_as(sql)
        .bind(scope.project)
        .bind(round)
        .fetch_optional(&mut *db)
        .await?)
}

async fn query_item_fp(
    db: &mut PgConnection,
    scope: &MediaScope<'_>,
) -> Result<Option<(String, Value)>, Error> {
    let round = scope.round.ok_or(Error::InvalidInput)?;
    let item = scope.item.ok_or(Error::InvalidInput)?;
    Ok(sqlx::query_as(include_str!("sql/tickets_item.sql"))
        .bind(scope.project)
        .bind(round)
        .bind(item)
        .fetch_optional(&mut *db)
        .await?)
}
