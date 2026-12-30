use crate::ActivityCursorCodec;
use checklist_store_core::Error;
use checklist_store_workspace_queries::{ActivityAnchor, ActivityEventRow, MAX_ACTIVITY_ROWS};
use checklist_wire_people::{ActivityData, ActivityPage, ActivityRow};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct CursorState {
    pub(crate) head: i64,
    pub(crate) basis: String,
    pub(crate) total: Option<i64>,
    pub(crate) after: Option<ActivityAnchor>,
    pub(crate) before: Option<ActivityAnchor>,
}

#[derive(Clone)]
pub(crate) struct PageBuildSpec<'a> {
    pub(crate) project: Option<&'a str>,
    pub(crate) state: CursorState,
    pub(crate) now: i64,
    pub(crate) limit: usize,
    pub(crate) total: i64,
    pub(crate) has_more: bool,
    pub(crate) has_prev: bool,
    pub(crate) cap: usize,
}

pub(crate) fn encode_cursor(state: &CursorState) -> Result<Vec<u8>, Error> {
    serde_json::to_vec(&(
        state.head,
        &state.basis,
        state.total,
        &state.after,
        &state.before,
    ))
    .map_err(|_| Error::Conflict)
}

fn valid_cursor_direction(
    after: Option<&ActivityAnchor>,
    before: Option<&ActivityAnchor>,
) -> bool {
    let valid = |a: &ActivityAnchor| !a.occurred_at.is_empty() && a.seq > 0;
    match (after, before) {
        (Some(a), None) => valid(a),
        (None, Some(b)) => valid(b),
        _ => false,
    }
}

pub(crate) fn decode_cursor(bytes: &[u8]) -> Result<CursorState, Error> {
    let (head, basis, total, after, before): (
        i64,
        String,
        Option<i64>,
        Option<ActivityAnchor>,
        Option<ActivityAnchor>,
    ) = serde_json::from_slice(bytes).map_err(|_| Error::CursorReset)?;
    if head <= 0
        || basis.is_empty()
        || total.is_none_or(|t| t < 0)
        || !valid_cursor_direction(after.as_ref(), before.as_ref())
    {
        return Err(Error::CursorReset);
    }
    Ok(CursorState {
        head,
        basis,
        total,
        after,
        before,
    })
}

fn seal_cursor(
    codec: &impl ActivityCursorCodec,
    norm: &Value,
    spec: &PageBuildSpec<'_>,
    after: Option<ActivityAnchor>,
    before: Option<ActivityAnchor>,
) -> Result<String, Error> {
    let state = CursorState {
        total: Some(spec.total.max(0)),
        after,
        before,
        ..spec.state.clone()
    };
    codec.seal(norm, spec.now, &encode_cursor(&state)?)
}

pub(crate) fn build_activity_page(
    spec: &PageBuildSpec<'_>,
    norm: &Value,
    codec: &impl ActivityCursorCodec,
    events: Vec<ActivityEventRow>,
) -> Result<ActivityPage, Error> {
    let anchors: Vec<ActivityAnchor> = events.iter().map(ActivityEventRow::anchor).collect();
    let prev_cursor = if spec.has_prev {
        anchors
            .first()
            .cloned()
            .map(|first| seal_cursor(codec, norm, spec, None, Some(first)))
            .transpose()?
    } else {
        None
    };
    let mut rows: Vec<ActivityRow> = events.into_iter().map(to_wire_row).collect();
    let sample_next = anchors
        .last()
        .cloned()
        .map(|last| seal_cursor(codec, norm, spec, Some(last), None))
        .transpose()?
        .unwrap_or_default();
    let count = fit_activity_rows(spec, &rows, prev_cursor.as_deref(), &sample_next)?;
    let has_more = count < rows.len() || (count > 0 && spec.has_more);
    rows.truncate(count);
    let next_cursor = if has_more {
        let last = anchors.get(count.saturating_sub(1)).cloned();
        Some(seal_cursor(codec, norm, spec, last, None)?)
    } else {
        None
    };
    Ok(ActivityPage {
        schema_version: 1,
        workspace_version: 1,
        surface: "activity".to_owned(),
        project_id: spec.project.map(str::to_owned),
        rows,
        total: spec.total.max(0).to_string(),
        has_more,
        next_cursor,
        previous_cursor: prev_cursor,
    })
}

fn to_wire_row(row: ActivityEventRow) -> ActivityRow {
    ActivityRow {
        id: row.id,
        project_id: row.project_id,
        kind: row.kind,
        created_at: row.created_at,
        data: ActivityData { reason: row.reason },
        task_id: row.task_id,
    }
}

fn fit_activity_rows(
    spec: &PageBuildSpec<'_>,
    rows: &[ActivityRow],
    prev_cursor: Option<&str>,
    sample_next: &str,
) -> Result<usize, Error> {
    let base = ActivityPage {
        schema_version: 1,
        workspace_version: 1,
        surface: "activity".to_owned(),
        project_id: spec.project.map(str::to_owned),
        rows: Vec::new(),
        total: spec.total.max(0).to_string(),
        has_more: false,
        next_cursor: None,
        previous_cursor: prev_cursor.map(str::to_owned),
    };
    let empty_bytes = envelope_bytes(&base)?;
    if rows.is_empty() {
        return if empty_bytes <= spec.cap {
            Ok(0)
        } else {
            Err(Error::ResultTooLarge)
        };
    }
    let continued = ActivityPage {
        has_more: true,
        next_cursor: Some(sample_next.to_owned()),
        ..base
    };
    let cont_bytes = envelope_bytes(&continued)?;
    let fitting = count_fitting(rows, spec, empty_bytes, cont_bytes)?;
    if fitting == 0 {
        Err(Error::ResultTooLarge)
    } else {
        Ok(fitting)
    }
}

fn count_fitting(
    rows: &[ActivityRow],
    spec: &PageBuildSpec<'_>,
    empty_bytes: usize,
    cont_bytes: usize,
) -> Result<usize, Error> {
    let mut used = 0usize;
    let mut fitting = 0usize;
    let max_take = spec.limit.min(MAX_ACTIVITY_ROWS);
    for (idx, row) in rows.iter().take(max_take).enumerate() {
        used += value_bytes(row)? + usize::from(idx > 0);
        let more_after = idx + 1 < rows.len() || spec.has_more;
        let overhead = if more_after { cont_bytes } else { empty_bytes };
        if used + overhead <= spec.cap {
            fitting = idx + 1;
        } else {
            break;
        }
    }
    Ok(fitting)
}

pub(crate) fn empty_page(project: Option<&str>) -> ActivityPage {
    ActivityPage {
        schema_version: 1,
        workspace_version: 1,
        surface: "activity".to_owned(),
        project_id: project.map(str::to_owned),
        rows: Vec::new(),
        total: "0".to_owned(),
        has_more: false,
        next_cursor: None,
        previous_cursor: None,
    }
}

pub(crate) fn serialize_page(page: ActivityPage) -> Result<Value, Error> {
    serde_json::to_value(page).map_err(|_| Error::Conflict)
}

fn envelope_bytes(page: &ActivityPage) -> Result<usize, Error> {
    let wrapped = json!({ "data": page });
    value_bytes(&wrapped)
}

fn value_bytes(value: &impl Serialize) -> Result<usize, Error> {
    serde_json::to_vec(value)
        .map(|bytes| bytes.len())
        .map_err(|_| Error::Conflict)
}
