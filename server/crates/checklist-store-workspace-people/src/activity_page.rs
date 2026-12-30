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
    pub(crate) prev: Option<ActivityAnchor>,
    pub(crate) has_prev: bool,
}

pub(crate) struct PageBuildSpec<'a> {
    pub(crate) project: Option<&'a str>,
    pub(crate) state: CursorState,
    pub(crate) now: i64,
    pub(crate) limit: usize,
    pub(crate) total: i64,
    pub(crate) cap: usize,
}

pub(crate) fn encode_cursor(state: &CursorState) -> Result<Vec<u8>, Error> {
    serde_json::to_vec(&(
        state.head,
        &state.basis,
        state.total,
        &state.after,
        &state.prev,
        state.has_prev,
    ))
    .map_err(|_| Error::Conflict)
}

fn valid_anchor_pair(
    after: Option<&ActivityAnchor>,
    prev: Option<&ActivityAnchor>,
    has_prev: bool,
) -> bool {
    let valid = |a: &ActivityAnchor| !a.occurred_at.is_empty() && a.seq > 0;
    let link_ok = if has_prev {
        after.is_some()
    } else {
        after.is_none() && prev.is_none()
    };
    link_ok && after.is_none_or(valid) && prev.is_none_or(valid)
}

pub(crate) fn decode_cursor(bytes: &[u8]) -> Result<CursorState, Error> {
    let (head, basis, total, after, prev, has_prev): (
        i64,
        String,
        Option<i64>,
        Option<ActivityAnchor>,
        Option<ActivityAnchor>,
        bool,
    ) = serde_json::from_slice(bytes).map_err(|_| Error::CursorReset)?;
    if head <= 0
        || basis.is_empty()
        || total.is_none_or(|t| t < 0)
        || !valid_anchor_pair(after.as_ref(), prev.as_ref(), has_prev)
    {
        return Err(Error::CursorReset);
    }
    Ok(CursorState {
        head,
        basis,
        total,
        after,
        prev,
        has_prev,
    })
}

fn seal_cursor(
    codec: &impl ActivityCursorCodec,
    norm: &Value,
    spec: &PageBuildSpec<'_>,
    after: Option<ActivityAnchor>,
    prev: Option<ActivityAnchor>,
    has_prev: bool,
) -> Result<String, Error> {
    let state = CursorState {
        total: Some(spec.total.max(0)),
        after,
        prev,
        has_prev,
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
    let prev_cursor = seal_previous(spec, norm, codec)?;
    let anchors: Vec<ActivityAnchor> = events.iter().map(ActivityEventRow::anchor).collect();
    let mut rows: Vec<ActivityRow> = events.into_iter().map(to_wire_row).collect();
    let sample_anchor = anchors.last().cloned();
    let sample_next = sample_anchor
        .map(|a| seal_cursor(codec, norm, spec, Some(a), spec.state.after.clone(), true))
        .transpose()?
        .unwrap_or_default();
    let count = fit_activity_rows(spec, &rows, prev_cursor.as_deref(), &sample_next)?;
    let has_more = count < rows.len();
    rows.truncate(count);
    let next_cursor = if has_more {
        let last = anchors.get(count.saturating_sub(1)).cloned();
        Some(seal_cursor(
            codec,
            norm,
            spec,
            last,
            spec.state.after.clone(),
            true,
        )?)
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

fn seal_previous(
    spec: &PageBuildSpec<'_>,
    norm: &Value,
    codec: &impl ActivityCursorCodec,
) -> Result<Option<String>, Error> {
    if !spec.state.has_prev {
        return Ok(None);
    }
    let has_prev = spec.state.prev.is_some();
    let token = seal_cursor(codec, norm, spec, spec.state.prev.clone(), None, has_prev)?;
    Ok(Some(token))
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
        let more_after = idx + 1 < rows.len();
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
