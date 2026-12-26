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

#[cfg(test)]
mod tests {
    use crate::{
        MediaScope,
        examples::fit_examples_page,
        fence::open_offset,
    };
    use checklist_domain::protocol::{ReadKind, ReadQuery};
    use checklist_store_activity::{Cursor, CursorKey};
    use serde_json::{Value, json};

    #[test]
    fn examples_page_byte_shortening_resumes_at_unfit_place_without_skip_or_repeat() {
        let query = ReadQuery::parse(ReadKind::MediaExamples, Some("limit=4")).unwrap();
        let scope = MediaScope {
            kind: ReadKind::MediaExamples,
            project: "proj-1",
            round: Some("r-1"),
            item: Some("i-1"),
            query: &query,
            can_read_tickets: false,
        };
        let key = CursorKey::new(1, [9; 32]);
        let cursor =
            Cursor::new(&key, 1_000, "examples-test", &json!({}), &json!({"p": "proj-1"})).unwrap();
        let valid: Vec<(usize, Value)> = [1usize, 3, 5, 7]
            .into_iter()
            .map(|place| (place, json!({"id": format!("ex-{place}"), "pad": "x".repeat(120)})))
            .collect();
        let (p1, more1) = fit_examples_page(&scope, &cursor, (0, 8, 10), &valid, 500).unwrap();
        assert!(more1);
        let ids1: Vec<&str> = p1["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids1, vec!["ex-1", "ex-3"]);
        let next1 = open_offset(&cursor, p1["next_cursor"].as_str()).unwrap();
        assert_eq!(next1, 5, "cursor must resume at the first skipped valid place");

        let (p2, more2) =
            fit_examples_page(&scope, &cursor, (next1, 8, 10), &valid[2..], 500).unwrap();
        assert!(more2);
        let ids2: Vec<&str> = p2["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids2, vec!["ex-5", "ex-7"]);
        let next2 = open_offset(&cursor, p2["next_cursor"].as_str()).unwrap();
        assert_eq!(next2, 8);
    }
}
