use checklist_store_media_authoring::{
    manifest::manifest_member_matches,
    targets::{check_borrowed_step, remaining_borrowed},
};
use checklist_store_media_decisions::{
    example_current_matches, example_decision_matches, example_manifest_matches,
    example_source_eligible,
};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};

pub(crate) struct RootCandidate {
    pub place: usize,
    pub target_id: String,
    pub decision_id: String,
    pub proved: bool,
    pub target_body: Value,
    pub source_body: Value,
    pub item_body: Value,
    pub decision_body: Value,
    pub decision_created_at: String,
    pub dec_manifest: Option<Value>,
    pub cur_manifest: Option<Value>,
    pub schema: Option<Value>,
}

pub(crate) fn root_eligible(
    display_round_id: &str,
    display_type_id: &str,
    root: &RootCandidate,
) -> bool {
    let source_id = root.source_body["id"].as_str().unwrap_or_default();
    let item_id = root.item_body["id"].as_str().unwrap_or_default();
    if !example_source_eligible(
        display_round_id,
        &json!(display_type_id),
        &root.source_body,
        &root.item_body,
        &root.decision_id,
    ) {
        return false;
    }
    if !example_decision_matches(
        root.proved,
        (source_id, item_id, &root.target_id),
        &root.decision_body,
        &root.target_body,
    ) {
        return false;
    }
    let (Some(dec_m), Some(cur_m)) = (root.dec_manifest.as_ref(), root.cur_manifest.as_ref())
    else {
        return false;
    };
    example_manifest_matches(dec_m, source_id, &root.decision_body)
        && cur_m["round_id"] == source_id
}

pub(crate) fn manifests_prove_candidate(
    root: &RootCandidate,
    verified: &HashMap<(String, String), HashMap<String, Value>>,
) -> Option<Value> {
    let source_id = root.source_body["id"].as_str()?;
    let item_id = root.item_body["id"].as_str()?;
    let dec_mid = root.dec_manifest.as_ref()?["id"].as_str()?;
    let cur_mid = root.cur_manifest.as_ref()?["id"].as_str()?;
    let dec_members = verified.get(&(source_id.to_owned(), dec_mid.to_owned()))?;
    let dec_entry = dec_members.get(item_id)?;
    if !manifest_member_matches(
        dec_entry,
        item_id,
        &root.target_id,
        &root.target_body["review_basis_signature"],
    ) {
        return None;
    }
    let cur_members = verified.get(&(source_id.to_owned(), cur_mid.to_owned()))?;
    cur_members.get(item_id).cloned()
}

pub(crate) fn current_target_valid(
    root: &RootCandidate,
    cur_member: &Value,
    cur_targets: &HashMap<String, Value>,
) -> bool {
    let Some(cur_tid) = cur_member["target_id"].as_str() else {
        return false;
    };
    let Some(cur_target) = cur_targets.get(cur_tid) else {
        return false;
    };
    let item_id = root.item_body["id"].as_str().unwrap_or_default();
    let source_id = root.source_body["id"].as_str().unwrap_or_default();
    cur_target["item_id"] == item_id
        && cur_target["round_id"] == source_id
        && cur_target["revision"] == cur_member["target_revision"]
        && cur_target["review_basis_signature"] == cur_member["review_basis_signature"]
        && example_current_matches(
            true,
            cur_target,
            &root.target_body["review_basis_signature"],
        )
}

pub(crate) fn prove_borrowed_loaded(
    item_body: &Value,
    candidates: &[&Value],
    pred_items: &HashMap<String, Value>,
    pred_targets: &HashMap<String, Value>,
) -> bool {
    let Some(start_id) = item_body["id"].as_str() else {
        return false;
    };
    let mut current = item_body;
    let mut seen = BTreeSet::from([start_id.to_owned()]);
    let mut remaining = candidates.to_vec();
    loop {
        remaining = remaining_borrowed(current, remaining);
        if remaining.is_empty() {
            return true;
        }
        let (Some(old), Some(kept_id)) = (
            current["predecessor_item_id"].as_str(),
            current["predecessor_target_id"].as_str(),
        ) else {
            return false;
        };
        let (Some(pred), Some(kept)) = (pred_items.get(old), pred_targets.get(kept_id)) else {
            return false;
        };
        if !check_borrowed_step(&mut seen, (old, pred, kept), &remaining) {
            return false;
        }
        current = pred;
    }
}
