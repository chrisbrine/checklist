//! Actionable single-call overview for one selected Triage (`triage_overview`, CL-653).

mod db;
mod db_extra;
mod delta;
mod format;

pub(in crate::work) use db::OpenReviewRow;
pub(in crate::work) use db_extra::load_open_reviews;

use checklist_store_projects::{
    ReadError,
    cursor_token::{open_json, open_offset, seal_json, seal_offset},
    triage_deltas::{
        SnapshotCursorState, TriageReadCaller, optional_cursor_str, parse_optional_bool,
        require_triage_id, triage_cursor_scope,
    },
    waits::load_tasks_waits_map,
};
use db::OverviewDb;
use delta::classify_delta;
use format::{MemberSummaryCounts, build_member_view, build_triage_header};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeMap;

const DEFAULT_LIMIT: usize = 25;
const MAX_LIMIT: usize = 100;
const MAX_CURSOR_FINGERPRINTS: usize = 32;

/// Verified caller identity and scope binding for `triage_overview`.
pub type OverviewCaller<'a> = TriageReadCaller<'a>;

struct OverviewQuery<'a> {
    triage_id: &'a str,
    limit: usize,
    page_cursor: Option<&'a str>,
    changed_only: bool,
    page_scope: Value,
    snap_scope: Value,
    prior: Option<SnapshotCursorState>,
}

fn parse_overview_query<'a>(
    caller: OverviewCaller<'_>,
    project: &str,
    args: &'a Value,
    cursor_key: &[u8; 32],
) -> Result<OverviewQuery<'a>, ReadError> {
    let triage_id = require_triage_id(args)?;
    let limit = parse_limit(args.get("limit"))?;
    let changed_only = parse_optional_bool(args.get("changed_only"), "changed_only", false)?;
    let page_cursor = optional_cursor_str(args, "cursor")?;
    let since_cursor = optional_cursor_str(args, "since_cursor")?;
    if changed_only && since_cursor.is_none() {
        return Err(ReadError::Rule("INVALID_INPUT", json!({"field": "since_cursor", "expected": "required when changed_only is true"})));
    }
    let page_scope = triage_cursor_scope(caller, project, triage_id, "triage_overview_page", Some((limit, changed_only, since_cursor)));
    let snap_scope = triage_cursor_scope(caller, project, triage_id, "triage_overview_snap", None);
    let prior = since_cursor.map(|tok| SnapshotCursorState::from_value(&open_json(cursor_key, &snap_scope, tok)?)).transpose()?;
    Ok(OverviewQuery { triage_id, limit, page_cursor, changed_only, page_scope, snap_scope, prior })
}

/// Build the compact, consistent actionable overview for one selected Triage.
pub async fn read_triage_overview(
    db: &mut PgConnection,
    caller: OverviewCaller<'_>,
    project: &str,
    args: &Value,
    cursor_key: &[u8; 32],
) -> Result<Value, ReadError> {
    let q = parse_overview_query(caller, project, args, cursor_key)?;
    let prior_ids: Vec<String> = q.prior.as_ref().map(|p| p.members.iter().map(|(id, _)| id.clone()).collect()).unwrap_or_default();
    let loaded = OverviewDb::load(db, project, q.triage_id, &prior_ids, (caller.owner, caller.session_id)).await?;
    let task_ids: Vec<String> = loaded.members.iter().map(|m| m.task_id.clone()).collect();
    let (out_waits, in_waits) = load_tasks_waits_map(db, project, &task_ids).await?;
    let prereq_refs: Vec<&str> = task_ids.iter().map(String::as_str).collect();
    let prereqs = checklist_store_tickets::prerequisites_many(db, project, &prereq_refs).await?;
    assemble_overview(
        caller,
        OverviewInputs { loaded: &loaded, out_waits: &out_waits, in_waits: &in_waits, prereqs: &prereqs },
        q.prior.as_ref(),
        (q.limit, q.page_cursor, q.changed_only),
        (cursor_key, &q.page_scope, &q.snap_scope),
    )
}

struct OverviewInputs<'a> {
    loaded: &'a OverviewDb,
    out_waits: &'a BTreeMap<String, Vec<Value>>,
    in_waits: &'a BTreeMap<String, Vec<Value>>,
    prereqs: &'a std::collections::HashMap<String, Vec<Value>>,
}

struct BuiltViews {
    counts: MemberSummaryCounts,
    views: Vec<Value>,
    fingerprints: Vec<(String, String)>,
    active_work: Vec<Value>,
    plan_members: Vec<Value>,
}

fn collect_member_views(caller_session: &str, inputs: &OverviewInputs<'_>) -> Result<BuiltViews, ReadError> {
    let loaded = inputs.loaded;
    let is_plan = loaded.orchestrator.is_none();
    let mut built = BuiltViews {
        counts: MemberSummaryCounts::default(),
        views: Vec::with_capacity(loaded.members.len()),
        fingerprints: Vec::with_capacity(loaded.members.len()),
        active_work: Vec::new(),
        plan_members: Vec::new(),
    };
    for m in &loaded.members {
        let out_w = inputs.out_waits.get(&m.task_id).map_or(&[][..], Vec::as_slice);
        let in_w = inputs.in_waits.get(&m.task_id).map_or(&[][..], Vec::as_slice);
        let pr = inputs.prereqs.get(&m.task_id).map_or(&[][..], Vec::as_slice);
        let (view, fp, is_active) = build_member_view(m, loaded, (out_w, in_w, pr), caller_session, &mut built.counts)?;
        let stub = json!({"task_id": m.task_id, "key": m.key, "title": m.title});
        if is_active { built.active_work.push(stub); } else if is_plan { built.plan_members.push(stub); }
        built.fingerprints.push((m.task_id.clone(), fp));
        built.views.push(view);
    }
    Ok(built)
}

fn assemble_overview(
    caller: OverviewCaller<'_>,
    inputs: OverviewInputs<'_>,
    prior: Option<&SnapshotCursorState>,
    (limit, page_cursor, changed_only): (usize, Option<&str>, bool),
    (cursor_key, page_scope, snap_scope): (&[u8; 32], &Value, &Value),
) -> Result<Value, ReadError> {
    let loaded = inputs.loaded;
    let mut built = collect_member_views(caller.session_id, &inputs)?;
    let prior_map: BTreeMap<&str, &str> = prior
        .map(|p| p.members.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect())
        .unwrap_or_default();
    let delta = prior.map(|p| classify_delta(p.at_epoch_us, p.truncated, &prior_map, &loaded.members, &loaded.exited, &built.fingerprints));
    if let Some(ref d) = delta { mark_changed_flags(&mut built.views, &d.changed_set); }
    let filtered: Vec<Value> = if changed_only {
        built.views.into_iter().filter(|v| v["changed_since_cursor"] == true).collect()
    } else {
        built.views
    };
    let total_filtered = filtered.len();
    let page_scope = if page_cursor.is_some() || total_filtered > limit {
        json!([page_scope, build_triage_header(loaded, &built.counts), built.fingerprints, delta.as_ref().map(|d| &d.json)])
    } else {
        Value::Null
    };
    let offset = page_cursor.map(|tok| open_offset(cursor_key, &page_scope, tok)).transpose()?.unwrap_or(0) as usize;
    let page_slice: Vec<Value> = filtered.into_iter().skip(offset).take(limit).collect();
    let has_more = offset + page_slice.len() < total_filtered;
    let next_cursor = has_more.then(|| seal_offset(cursor_key, &page_scope, (offset + page_slice.len()) as i64)).transpose()?;
    let truncated = built.fingerprints.len() > MAX_CURSOR_FINGERPRINTS;
    let exit_tracking_truncated = prior.is_some_and(|p| p.truncated);
    let snap_payload = json!({
        "triage_revision": loaded.triage.revision, "at_epoch_us": loaded.now_epoch_us, "truncated": truncated,
        "members": built.fingerprints.into_iter().take(MAX_CURSOR_FINGERPRINTS).collect::<Vec<_>>()
    });
    let snapshot_cursor = seal_json(cursor_key, snap_scope, &snap_payload)?;
    Ok(finalize_overview_json(
        loaded, &built.counts, (loaded.orchestrator.is_none(), built.plan_members, built.active_work),
        (page_slice, limit, offset, total_filtered, has_more, next_cursor),
        (snapshot_cursor, delta.map(|d| d.json), truncated, exit_tracking_truncated),
    ))
}

fn finalize_overview_json(
    loaded: &OverviewDb,
    counts: &MemberSummaryCounts,
    (is_plan, plan_members, active_work): (bool, Vec<Value>, Vec<Value>),
    (page_slice, limit, offset, total_filtered, has_more, next_cursor): (
        Vec<Value>,
        usize,
        usize,
        usize,
        bool,
        Option<String>,
    ),
    (snapshot_cursor, changed_since_cursor, cursor_truncated, exit_tracking_truncated): (String, Option<Value>, bool, bool),
) -> Value {
    let header = build_triage_header(loaded, counts);
    let mode = if loaded.triage.archived {
        "archived"
    } else if is_plan {
        "plan"
    } else {
        "orchestrated"
    };
    json!({
        "read_only": true,
        "grants_authority": false,
        "project_id": loaded.project_id,
        "triage": header,
        "membership_mode": mode,
        "plan_membership": {"is_plan": is_plan, "count": plan_members.len(), "members": plan_members},
        "active_work": {"count": active_work.len(), "members": active_work},
        "summary": counts.to_json(loaded.members.len()),
        "members": page_slice,
        "page": {
            "limit": limit, "offset": offset, "returned": page_slice.len(),
            "total_matching": total_filtered, "total_members": loaded.members.len(),
            "members_truncated": loaded.members_truncated,
            "cursor_members_truncated": cursor_truncated,
            "exit_tracking_truncated": exit_tracking_truncated,
            "has_more": has_more, "next_cursor": next_cursor
        },
        "snapshot_cursor": snapshot_cursor,
        "changed_since_cursor": changed_since_cursor
    })
}

fn mark_changed_flags(views: &mut [Value], changed: &std::collections::BTreeSet<String>) {
    for view in views {
        let is_changed = view["task_id"]
            .as_str()
            .is_some_and(|id| changed.contains(id));
        view["changed_since_cursor"] = json!(is_changed);
    }
}

fn parse_limit(value: Option<&Value>) -> Result<usize, ReadError> {
    match value {
        None | Some(Value::Null) => Ok(DEFAULT_LIMIT),
        Some(v) => match v.as_i64() {
            Some(n) if (1..=MAX_LIMIT as i64).contains(&n) => Ok(n as usize),
            _ => Err(ReadError::Rule(
                "INVALID_INPUT",
                json!({"field": "limit", "expected": "integer between 1 and 100"}),
            )),
        },
    }
}


