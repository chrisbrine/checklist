//! Fingerprinting and incremental delta classification for `triage_overview` (CL-653).

use super::db::{ExitedMemberRow, OverviewMemberRow};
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

// Fingerprint exactly the scoped view, before setting transient change flags.
pub(super) fn member_fingerprint(view: &Value) -> Result<String, ReadError> {
    let digest = Digest::canonical(view).map_err(checklist_store_core::Error::from)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_counts_do_not_hide_partial_answers_or_replacements() {
        let mut view = json!({"outstanding_reply":{"count":1,"items":[{"message_id":"m","state":"pending"}]}});
        let before = member_fingerprint(&view).unwrap();
        view["outstanding_reply"]["items"][0]["state"] = json!("partially_answered");
        let partial = member_fingerprint(&view).unwrap();
        assert_ne!(before, partial);
        view["outstanding_reply"]["items"][0]["message_id"] = json!("new");
        assert_ne!(partial, member_fingerprint(&view).unwrap());
    }
}
