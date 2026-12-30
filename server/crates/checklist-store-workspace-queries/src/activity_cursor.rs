use checklist_domain::identity::identifier_valid;
use checklist_store_core::Error;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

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

/// Inputs for one partition-pruned, keyset-paginated Activity read.
pub struct ActivitySliceRequest<'a> {
    pub projects: &'a [String],
    pub floor: i64,
    pub head: i64,
    pub text: &'a str,
    pub limit: usize,
    pub owner: bool,
    pub after: Option<&'a ActivityAnchor>,
    pub frozen_total: Option<i64>,
}

/// Result of one Activity slice read (at most `limit + 1` rows plus frozen exact total).
pub struct ActivitySlice {
    pub rows: Vec<ActivityEventRow>,
    pub total: i64,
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

/// Decoded keyset cursor state for native owner-inbox Activity pagination.
pub struct OwnerActivityCursor {
    pub head: i64,
    pub total: Option<i64>,
    pub after: Option<ActivityAnchor>,
    pub prev: Option<ActivityAnchor>,
    pub has_prev: bool,
}

impl OwnerActivityCursor {
    pub fn first_page(head: i64) -> Self {
        Self {
            head,
            total: None,
            after: None,
            prev: None,
            has_prev: false,
        }
    }

    pub fn decode(
        snapshot: &str,
        after: (i32, &str, &str),
        floor: i64,
        head_max: i64,
    ) -> Result<Self, Error> {
        let (head, total) = parse_snapshot(snapshot, floor, head_max)?;
        let has_prev = parse_has_prev(after.0)?;
        let after_pos = parse_activity_anchor(after.1)?;
        let prev_pos = parse_activity_anchor(after.2)?;
        validate_cursor_links(has_prev, after_pos.as_ref(), prev_pos.as_ref())?;
        Ok(Self {
            head,
            total: Some(total),
            after: after_pos,
            prev: prev_pos,
            has_prev,
        })
    }

    pub fn encode_link(
        after: Option<&ActivityAnchor>,
        prev: Option<&ActivityAnchor>,
        has_prev: bool,
    ) -> Result<(i32, String, String), Error> {
        let after_s = after
            .map(serde_json::to_string)
            .transpose()
            .map_err(|_| Error::Conflict)?
            .unwrap_or_default();
        let prev_s = prev
            .map(serde_json::to_string)
            .transpose()
            .map_err(|_| Error::Conflict)?
            .unwrap_or_default();
        Ok((i32::from(has_prev), after_s, prev_s))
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

fn parse_has_prev(raw: i32) -> Result<bool, Error> {
    match raw {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(Error::CursorReset),
    }
}

fn validate_cursor_links(
    has_prev: bool,
    after: Option<&ActivityAnchor>,
    prev: Option<&ActivityAnchor>,
) -> Result<(), Error> {
    let ok = if has_prev {
        after.is_some()
    } else {
        after.is_none() && prev.is_none()
    };
    if !ok {
        return Err(Error::CursorReset);
    }
    Ok(())
}

fn parse_activity_anchor(raw: &str) -> Result<Option<ActivityAnchor>, Error> {
    if raw.is_empty() {
        return Ok(None);
    }
    let anchor: ActivityAnchor = serde_json::from_str(raw).map_err(|_| Error::CursorReset)?;
    if anchor.occurred_at.is_empty() || anchor.seq <= 0 {
        return Err(Error::CursorReset);
    }
    Ok(Some(anchor))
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
