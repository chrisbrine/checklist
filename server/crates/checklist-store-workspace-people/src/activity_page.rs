use crate::ActivityCursorCodec;
use checklist_store_core::Error;
use checklist_store_workspace_queries::MAX_ACTIVITY_ROWS;
use checklist_wire_people::{ActivityPage, ActivityRow};
use serde::Serialize;
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CursorState {
    pub(crate) head: i64,
    pub(crate) offset: i64,
    pub(crate) prev: Option<i64>,
}

pub(crate) struct PageBuildSpec<'a> {
    pub(crate) project: Option<&'a str>,
    pub(crate) state: CursorState,
    pub(crate) now: i64,
    pub(crate) limit: usize,
    pub(crate) total: i64,
    pub(crate) cap: usize,
}

pub(crate) fn encode_cursor(state: CursorState) -> Result<Vec<u8>, Error> {
    serde_json::to_vec(&json!([state.head, state.offset, state.prev])).map_err(|_| Error::Conflict)
}

pub(crate) fn decode_cursor(bytes: &[u8]) -> Result<CursorState, Error> {
    let (head, offset, prev): (i64, i64, Option<i64>) =
        serde_json::from_slice(bytes).map_err(|_| Error::CursorReset)?;
    if offset < 0 || prev.is_some_and(|p| p < 0 || p >= offset) {
        return Err(Error::CursorReset);
    }
    Ok(CursorState { head, offset, prev })
}

fn seal_cursor(
    codec: &impl ActivityCursorCodec,
    norm: &Value,
    now: i64,
    state: CursorState,
) -> Result<String, Error> {
    codec.seal(norm, now, &encode_cursor(state)?)
}

pub(crate) fn build_activity_page(
    spec: &PageBuildSpec<'_>,
    norm: &Value,
    codec: &impl ActivityCursorCodec,
    mut rows: Vec<ActivityRow>,
) -> Result<ActivityPage, Error> {
    let prev_cursor = seal_previous(spec, norm, codec)?;
    let sample_next = seal_cursor(
        codec,
        norm,
        spec.now,
        CursorState {
            head: spec.state.head,
            offset: spec.state.offset + spec.limit as i64,
            prev: Some(spec.state.offset),
        },
    )?;
    let count = fit_activity_rows(spec, &rows, prev_cursor.as_deref(), &sample_next)?;
    rows.truncate(count);
    let next_offset = spec.state.offset + count as i64;
    let has_more = next_offset < spec.total;
    let next_cursor = has_more
        .then(|| {
            seal_cursor(
                codec,
                norm,
                spec.now,
                CursorState {
                    head: spec.state.head,
                    offset: next_offset,
                    prev: Some(spec.state.offset),
                },
            )
        })
        .transpose()?;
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

fn seal_previous(
    spec: &PageBuildSpec<'_>,
    norm: &Value,
    codec: &impl ActivityCursorCodec,
) -> Result<Option<String>, Error> {
    if spec.state.offset <= 0 {
        return Ok(None);
    }
    let back = spec
        .state
        .prev
        .unwrap_or_else(|| (spec.state.offset - spec.limit as i64).max(0))
        .clamp(0, spec.state.offset - 1);
    let token = seal_cursor(
        codec,
        norm,
        spec.now,
        CursorState {
            head: spec.state.head,
            offset: back,
            prev: None,
        },
    )?;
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
        let more_after = spec.state.offset + (idx as i64) + 1 < spec.total;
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
