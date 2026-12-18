//! Fingerprinting and incremental delta classification for `triage_overview` (CL-653).

use super::db::{ExitedMemberRow, LatestVerdictRow, OpenReviewRow, OverviewMemberRow};
use checklist_domain::identity::Digest;
use checklist_store_projects::{
    ReadError,
    triage_deltas::{diff_member_fingerprints, format_exited_members},
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub(super) struct DeltaResult {
    pub changed_set: BTreeSet<String>,
    pub json: Value,
}

pub(super) fn member_fingerprint(
    m: &OverviewMemberRow,
    open_reqs: &[OpenReviewRow],
    latest_v: Option<&LatestVerdictRow>,
    (out_waits, in_waits, prereqs): (&[Value], &[Value], &[Value]),
    (pending_req, blocking_req, open_dirs, replies_len, cp_id): (i64, i64, i64, usize, Option<&str>),
) -> Result<String, ReadError> {
    let out_sig: Vec<_> = out_waits
        .iter()
        .map(|w| (&w["id"], &w["revision"], &w["release_condition_met"]))
        .collect();
    let in_sig: Vec<_> = in_waits
        .iter()
        .map(|w| (&w["id"], &w["revision"], &w["release_condition_met"]))
        .collect();
    let prereq_sig: Vec<_> = prereqs
        .iter()
        .map(|p| (&p["task_id"], &p["required"], &p["satisfied"]))
        .collect();
    let rev_sig: Vec<_> = open_reqs
        .iter()
        .map(|r| (&r.review_request_id, &r.gate, &r.state, &r.reviewer_session_id))
        .collect();
    let payload = json!([
        m.revision, m.status_id, m.active_attempt_id, m.attempt_revision,
        m.current_manifest_id, m.waiting_for_resource, m.open_blocking_findings,
        cp_id, rev_sig, latest_v.map(|v| &v.review_id),
        out_sig, in_sig, prereq_sig, pending_req, blocking_req, open_dirs, replies_len
    ]);
    let digest = Digest::canonical(&payload).map_err(checklist_store_core::Error::from)?;
    Ok(digest.to_string()[..12].to_owned())
}

pub(super) fn classify_delta(
    since_epoch_us: i64,
    truncated: bool,
    prior_map: &BTreeMap<&str, &str>,
    members: &[OverviewMemberRow],
    exited: &[ExitedMemberRow],
    fingerprints: &[(String, String)],
) -> DeltaResult {
    let current_ids: BTreeSet<&str> = members.iter().map(|m| m.task_id.as_str()).collect();
    let (changed, added) = diff_member_fingerprints(
        since_epoch_us,
        truncated,
        prior_map,
        members
            .iter()
            .zip(fingerprints)
            .map(|(m, (_, fp))| (m.task_id.as_str(), m.joined_epoch_us, m.updated_epoch_us, fp.as_str())),
    );
    let moved = format_exited_members(since_epoch_us, prior_map, &current_ids, exited);
    let exited_ids: Vec<&str> = moved.iter().filter_map(|v| v["task_id"].as_str()).collect();
    let changed_ids: Vec<&String> = changed.iter().collect();
    let json = json!({
        "cursor_valid": true,
        "changed_task_ids": changed_ids,
        "added_task_ids": added,
        "exited_task_ids": exited_ids,
        "moved_members": moved
    });
    DeltaResult { changed_set: changed, json }
}
