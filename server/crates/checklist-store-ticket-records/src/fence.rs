//! Event fence, deterministic ETags, and cursor binding (CL-921).

use crate::{
    RecordReply, RecordScope,
    paging::{PageCursor, open_offset},
};
use checklist_domain::{identity::Digest, protocol::ReadKind};
use checklist_store_activity::{Cursor, CursorKey};
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;

const RECORD_CURSOR_DOMAIN: &str = "browser-ticket-records-v1";
pub(crate) const BATCH_MEMBERS_DOMAIN: &str = "browser-ticket-batch-members-v1";

pub(crate) enum TargetCheck<'a> {
    None,
    Triage(&'a str),
    Batch(&'a str),
    Manifest(&'a str, &'a str),
}

impl<'a> TargetCheck<'a> {
    fn params(&self) -> (&'static str, &'a str, &'a str) {
        match *self {
            Self::None => ("none", "", ""),
            Self::Triage(id) => ("triage", id, ""),
            Self::Batch(id) => ("batch", id, ""),
            Self::Manifest(task, id) => ("manifest", task, id),
        }
    }
}

pub(crate) struct PreparedRead<'a> {
    pub page: PageCursor<'a>,
    pub plain: String,
    pub bucketed: String,
    now: i64,
    cursor_seq: i64,
    epoch: i64,
    key: &'a CursorKey,
    binding: Value,
}

impl<'a> PreparedRead<'a> {
    pub(crate) fn etags(&self) -> Option<(&str, &str)> {
        Some((&self.plain, &self.bucketed))
    }

    pub(crate) fn sub_cursor(
        &self,
        scope: &RecordScope<'_>,
        domain: &'static str,
    ) -> Result<Cursor<'a>, Error> {
        let normalized = json!([
            scope.kind,
            scope.project,
            scope.object,
            self.cursor_seq,
            self.epoch
        ]);
        Cursor::new(self.key, self.now, domain, &self.binding, &normalized)
    }
}

pub(crate) enum Gate<'a> {
    NotModified(RecordReply),
    Continue(PreparedRead<'a>),
}

pub(crate) async fn prepare_read<'a>(
    db: &mut PgConnection,
    scope: &RecordScope<'_>,
    key: &'a CursorKey,
    binding: &Value,
    validator: Option<&str>,
    target: TargetCheck<'_>,
) -> Result<Gate<'a>, Error> {
    let (kind_tag, target_a, target_b) = target.params();
    type FenceRow = (i64, i64, i64, i64, i64, String);
    let (cursor_seq, validator_seq, event_count, epoch, now, agent_rev): FenceRow =
        sqlx::query_as(include_str!("sql/fence.sql"))
            .bind(scope.project)
            .bind(scope.event_families)
            .bind(scope.request_access.owner)
            .bind(scope.can_read_agents)
            .bind(kind_tag)
            .bind(target_a)
            .bind(target_b)
            .fetch_optional(&mut *db)
            .await?
            .ok_or(Error::NotFound)?;
    let normalized = json!([
        scope.kind,
        scope.project,
        scope.object,
        scope.item,
        scope.query.without_cursor(),
        cursor_seq,
        epoch,
        agent_rev
    ]);
    let cursor = Cursor::new(key, now, RECORD_CURSOR_DOMAIN, binding, &normalized)?;
    let offset = resolve_offset(scope, &cursor, key, binding, (now, cursor_seq, epoch))?;
    let state = json!([cursor_seq, validator_seq, event_count, epoch, agent_rev]);
    let (plain, bucketed) = compute_tags(scope, key, binding, &state, now.div_euclid(3600))?;
    if scope.kind.cacheable(scope.query)
        && let Some(given) = validator
        && (given == plain || given == bucketed)
    {
        return Ok(Gate::NotModified(RecordReply::not_modified(
            given.to_owned(),
        )));
    }
    Ok(Gate::Continue(PreparedRead {
        page: PageCursor {
            cursor,
            offset,
            limit: scope.query.limit(25),
        },
        plain,
        bucketed,
        now,
        cursor_seq,
        epoch,
        key,
        binding: binding.clone(),
    }))
}

fn resolve_offset(
    scope: &RecordScope<'_>,
    cursor: &Cursor<'_>,
    key: &CursorKey,
    binding: &Value,
    (now, cursor_seq, epoch): (i64, i64, i64),
) -> Result<usize, Error> {
    if scope.kind.paged() {
        return open_offset(cursor, scope.query.get("cursor"));
    }
    if scope.kind == ReadKind::BatchDetail {
        let norm = json!([scope.kind, scope.project, scope.object, cursor_seq, epoch]);
        let sub = Cursor::new(key, now, BATCH_MEMBERS_DOMAIN, binding, &norm)?;
        return open_offset(&sub, scope.query.get("members"));
    }
    Ok(0)
}

pub(crate) async fn uncached_cursor<'a>(
    db: &mut PgConnection,
    scope: &RecordScope<'_>,
    key: &'a CursorKey,
    binding: &Value,
) -> Result<PageCursor<'a>, Error> {
    let (epoch, now): (i64, i64) = sqlx::query_as(include_str!("sql/cursor_epoch.sql"))
        .fetch_one(&mut *db)
        .await?;
    cursor_from_epoch(scope, key, binding, epoch, now)
}

pub(crate) fn cursor_from_epoch<'a>(
    scope: &RecordScope<'_>,
    key: &'a CursorKey,
    binding: &Value,
    epoch: i64,
    now: i64,
) -> Result<PageCursor<'a>, Error> {
    let normalized = json!([
        scope.kind,
        scope.project,
        scope.object,
        scope.item,
        scope.query.without_cursor(),
        epoch
    ]);
    let cursor = Cursor::new(key, now, RECORD_CURSOR_DOMAIN, binding, &normalized)?;
    let offset = open_offset(&cursor, scope.query.get("cursor"))?;
    Ok(PageCursor {
        cursor,
        offset,
        limit: scope.query.limit(25),
    })
}

fn compute_tags(
    scope: &RecordScope<'_>,
    key: &CursorKey,
    binding: &Value,
    state: &Value,
    bucket: i64,
) -> Result<(String, String), Error> {
    let selector = json!([
        scope.kind,
        scope.project,
        scope.object,
        scope.item,
        scope.query
    ]);
    let plain = validator_tag(binding, &selector, state, None)?;
    let key_fp = key.fingerprint()?;
    let bucketed = validator_tag(binding, &selector, state, Some((bucket, &key_fp)))?;
    Ok((plain, bucketed))
}

fn validator_tag(
    binding: &Value,
    selector: &Value,
    state: &Value,
    cursor_window: Option<(i64, &Digest)>,
) -> Result<String, Error> {
    let hash = Digest::canonical(&(
        "checklist-browser-read-v2",
        binding,
        selector,
        cursor_window,
        state,
    ))?;
    Ok(format!("\"{hash}\""))
}
