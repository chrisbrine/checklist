use checklist_domain::identity::identifier_valid;
use checklist_store_core::Error;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sqlx::PgConnection;

#[derive(sqlx::FromRow)]
pub(crate) struct RawEventRow {
    pub(crate) id: String,
    pub(crate) project_id: String,
    pub(crate) created_at: String,
    pub(crate) cursor_at: String,
    pub(crate) seq: i64,
    pub(crate) visibility: String,
    pub(crate) task_id: Option<String>,
    pub(crate) browser_visible: bool,
    pub(crate) kind: String,
    pub(crate) reason: Option<String>,
}

#[derive(sqlx::FromRow)]
pub(crate) struct MonthWindow {
    pub(crate) start_at: String,
    pub(crate) end_at: String,
    pub(crate) contains_after: bool,
    pub(crate) strictly_older: bool,
    pub(crate) contains_before: bool,
    pub(crate) strictly_newer: bool,
}

pub const MAX_ACTIVITY_ROWS: usize = 50;
pub const MAX_SEARCH_BYTES: usize = 4000;

/// Keyset position `(occurred_at, seq)` for newest-first Activity pagination.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ActivityAnchor {
    pub occurred_at: String,
    pub seq: i64,
}

/// One projected Activity event row returned by the partition-walking reader.
#[derive(Clone, Debug)]
pub struct ActivityEventRow {
    pub id: String,
    pub project_id: String,
    pub created_at: String,
    pub cursor_at: String,
    pub seq: i64,
    pub task_id: Option<String>,
    pub kind: String,
    pub reason: Option<String>,
}

impl ActivityEventRow {
    pub fn anchor(&self) -> ActivityAnchor {
        ActivityAnchor {
            occurred_at: self.cursor_at.clone(),
            seq: self.seq,
        }
    }
}

/// Inputs for one partition-pruned, bidirectional keyset-paginated Activity read.
/// At most one of `after` (forward/older) or `before` (backward/newer) may be `Some`.
pub struct ActivitySliceRequest<'a> {
    pub projects: &'a [String],
    pub floor: i64,
    pub head: i64,
    pub text: &'a str,
    pub limit: usize,
    pub owner: bool,
    pub after: Option<&'a ActivityAnchor>,
    pub before: Option<&'a ActivityAnchor>,
    pub frozen_total: Option<i64>,
}

/// Result of one Activity slice read in newest-first display order (at most `limit` rows).
pub struct ActivitySlice {
    pub rows: Vec<ActivityEventRow>,
    pub total: i64,
    pub has_more: bool,
    pub has_prev: bool,
}

pub fn validate_activity_filter<'a>(
    project_id: Option<&str>,
    text: Option<&'a str>,
    limit: Option<usize>,
) -> Result<(usize, &'a str), Error> {
    let limit = limit.unwrap_or(MAX_ACTIVITY_ROWS);
    let trimmed = text.unwrap_or_default().trim();
    if !(1..=MAX_ACTIVITY_ROWS).contains(&limit)
        || trimmed.len() > MAX_SEARCH_BYTES
        || trimmed.contains('\0')
        || project_id.is_some_and(|id| !identifier_valid(id))
    {
        return Err(Error::InvalidInput);
    }
    Ok((limit, trimmed))
}

/// Compact digest of trashed/purged tickets in `projects` used to invalidate
/// Activity cursors when trash/restore changes event membership or ticket links.
pub async fn activity_visibility_basis(
    db: &mut PgConnection,
    projects: &[String],
) -> Result<String, Error> {
    let basis: String = sqlx::query_scalar(
        "SELECT COALESCE(
             encode(
                 checklist.owner_inbox_digest(
                     convert_to(
                         project_id || ':' || id || ':' || trashed::text || ':' || purged::text,
                         'UTF8'
                     ) ORDER BY project_id COLLATE \"C\", id COLLATE \"C\"
                 ),
                 'hex'
             ),
             'clean'
         )
         FROM checklist.tickets
         WHERE project_id = ANY($1::text[]) AND (trashed OR purged)",
    )
    .bind(projects)
    .fetch_one(db)
    .await?;
    Ok(basis)
}

pub(crate) fn matches_text(kind: &str, reason: Option<&str>, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    let kind_lower = kind.to_lowercase();
    if kind_lower.contains(needle) || kind_lower.replace('_', " ").contains(needle) {
        return true;
    }
    reason.is_some_and(|r| r.to_lowercase().contains(needle))
}

/// Decoded bidirectional keyset cursor state for native owner-inbox Activity pagination.
pub struct OwnerActivityCursor {
    pub head: i64,
    pub total: Option<i64>,
    pub after: Option<ActivityAnchor>,
    pub before: Option<ActivityAnchor>,
}

impl OwnerActivityCursor {
    pub fn first_page(head: i64) -> Self {
        Self {
            head,
            total: None,
            after: None,
            before: None,
        }
    }

    pub fn decode(
        snapshot: &str,
        key: (i32, &str, &str),
        floor: i64,
        head_max: i64,
    ) -> Result<Self, Error> {
        let (head, total) = parse_snapshot(snapshot, floor, head_max)?;
        if !key.2.is_empty() {
            return Err(Error::CursorReset);
        }
        let anchor = parse_activity_anchor(key.1)?;
        let (after, before) = match key.0 {
            1 => (Some(anchor), None),
            2 => (None, Some(anchor)),
            _ => return Err(Error::CursorReset),
        };
        Ok(Self {
            head,
            total: Some(total),
            after,
            before,
        })
    }

    pub fn encode_next(anchor: &ActivityAnchor) -> Result<(i32, String, String), Error> {
        let encoded = serde_json::to_string(anchor).map_err(|_| Error::Conflict)?;
        Ok((1, encoded, String::new()))
    }

    pub fn encode_prev(anchor: &ActivityAnchor) -> Result<(i32, String, String), Error> {
        let encoded = serde_json::to_string(anchor).map_err(|_| Error::Conflict)?;
        Ok((2, encoded, String::new()))
    }
}

fn parse_snapshot(snapshot: &str, floor: i64, head_max: i64) -> Result<(i64, i64), Error> {
    let (head_s, total_s) = snapshot.split_once(':').ok_or(Error::CursorReset)?;
    let head: i64 = head_s.parse().map_err(|_| Error::CursorReset)?;
    let total: i64 = total_s.parse().map_err(|_| Error::CursorReset)?;
    if !(floor..=head_max).contains(&head) || total < 0 {
        return Err(Error::CursorReset);
    }
    Ok((head, total))
}

fn parse_activity_anchor(raw: &str) -> Result<ActivityAnchor, Error> {
    if raw.is_empty() {
        return Err(Error::CursorReset);
    }
    let anchor: ActivityAnchor = serde_json::from_str(raw).map_err(|_| Error::CursorReset)?;
    if anchor.occurred_at.is_empty() || anchor.seq <= 0 {
        return Err(Error::CursorReset);
    }
    Ok(anchor)
}

/// Project one Activity event row into the native owner-inbox JSON row shape.
pub fn project_owner_activity_row(row: ActivityEventRow) -> Value {
    let mut data = Map::new();
    if let Some(reason) = row.reason {
        data.insert("reason".to_owned(), Value::String(reason));
    }
    json!({
        "id": row.id,
        "project_id": row.project_id,
        "kind": row.kind,
        "occurred_at": row.created_at,
        "data": Value::Object(data),
    })
}
