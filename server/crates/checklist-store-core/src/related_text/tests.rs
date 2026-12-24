use super::*;
use serde_json::{Value, json};
use std::collections::BTreeSet;

fn make_tokens(title: &str, body: &str, paths: &[&str]) -> QueryTokens {
    let title_tokens = tokenize_text(title);
    let body_tokens = tokenize_text(body);
    let path_vec: Vec<String> = paths.iter().map(|s| (*s).to_owned()).collect();
    let path_tokens = tokenize_paths(&path_vec);
    let mut all_tokens = title_tokens.clone();
    all_tokens.extend(body_tokens.iter().cloned());
    all_tokens.extend(path_tokens.iter().cloned());
    QueryTokens {
        title_norm: normalize_title(title),
        fts_english: build_fts_or(&title_tokens, &body_tokens, &path_tokens, false),
        fts_simple: build_fts_or(&title_tokens, &body_tokens, &path_tokens, true),
        title_tokens,
        path_tokens,
        all_tokens,
        explicit_keys: Vec::new(),
    }
}

struct OwnedCand {
    id: String,
    key: String,
    title: String,
    brief: String,
    cat: String,
    acc: Value,
    fts: f64,
}

impl OwnedCand {
    fn new(
        (id, key, title, brief): (&str, &str, &str, &str),
        cat: &str,
        acc: Value,
        fts: f64,
    ) -> Self {
        Self {
            id: id.into(),
            key: key.into(),
            title: title.into(),
            brief: brief.into(),
            cat: cat.into(),
            acc,
            fts,
        }
    }

    fn as_input(&self) -> CandidateInput<'_> {
        CandidateInput {
            id: &self.id,
            key: &self.key,
            title: &self.title,
            brief: &self.brief,
            epic_id: Some("epic-1"),
            status_category: &self.cat,
            acceptance: &self.acc,
            duplicate_of_task_id: None,
            fts_rank: self.fts,
            simple_rank: self.fts * 0.5,
        }
    }
}

fn sample_corpus() -> Vec<OwnedCand> {
    vec![
        OwnedCand::new(
            (
                "dup-1",
                "CL-705",
                "Fix stale cursor reset dropping search filters in task_list",
                "Preserve active search filters and archived flag when CURSOR_RESET triggers during paging.",
            ),
            "queued",
            json!(["Keep active text and status filters intact after CURSOR_RESET"]),
            0.72,
        ),
        OwnedCand::new(
            (
                "done-1",
                "CL-612",
                "Cursor reset recovery for filtered ticket pagination",
                "Previously completed fix ensuring ticket_page query preserves filter predicates on reset.",
            ),
            "done",
            json!(["Pagination recovers cleanly from CURSOR_RESET without dropping filters"]),
            0.42,
        ),
        OwnedCand::new(
            (
                "part-1",
                "CL-642",
                "Safe CURSOR_RESET refresh in changes_list feed",
                "Handle opaque cursor expiration in activity change feed without acknowledging deliveries.",
            ),
            "active",
            json!(["Refresh cursor safely on CURSOR_RESET"]),
            0.24,
        ),
        OwnedCand::new(
            (
                "noise-1",
                "CL-310",
                "Fix icon upload thumbnail validation error",
                "Check image dimensions and return error when project icon exceeds 2048 pixels.",
            ),
            "queued",
            json!(["Reject oversized project icons"]),
            0.01,
        ),
        OwnedCand::new(
            (
                "noise-2",
                "CL-401",
                "Add ticket check for server update test",
                "Verify generic server ticket update flow works cleanly.",
            ),
            "queued",
            json!(["Run server ticket check"]),
            0.02,
        ),
    ]
}

#[test]
fn tokenizer_splits_identifiers_and_extracts_keys() {
    let toks = tokenize_text("Fix work_source_capture CursorReset on CL-725");
    assert!(toks.contains("work_source_capture"));
    assert!(toks.contains("capture"));
    assert!(toks.contains("cursor"));
    let mut keys = BTreeSet::new();
    extract_keys_from("Follow up on cl-654 and CL-655", "CL-", &mut keys);
    assert!(keys.contains("CL-654") && keys.contains("CL-655"));
}

#[test]
fn corpus_ranks_duplicates_overlaps_completed_and_filters_unrelated() {
    let sig = make_tokens(
        "Fix stale cursor reset losing search filters on task_list",
        "When CURSOR_RESET fires during pagination, preserve active filters and archived flag.",
        &["server/crates/checklist-store-project-service/src/projects/ticket_page/query.rs"],
    );
    let owned = sample_corpus();
    let inputs: Vec<_> = owned.iter().map(OwnedCand::as_input).collect();
    let ranked = rank_candidates((None, None), &sig, &inputs, &BTreeSet::new(), &[]);
    assert_eq!(owned[ranked[0].index].key, "CL-705");
    assert_eq!(ranked[0].classification, "likely_duplicate");
    assert!(
        ranked
            .iter()
            .any(|r| owned[r.index].key == "CL-612" && owned[r.index].cat == "done")
    );
    assert!(
        ranked
            .iter()
            .any(|r| owned[r.index].key == "CL-642" && r.classification == "related")
    );
    assert!(
        !ranked
            .iter()
            .any(|r| matches!(owned[r.index].key.as_str(), "CL-310" | "CL-401"))
    );
    assert!(!ranked[0].matched_acceptance.is_empty());
}

#[test]
fn explicit_key_and_relation_hits_keep_distinct_duplicate_classification() {
    let sig = make_tokens("Build telemetry dashboard referencing CL-100", "", &[]);
    let owned = [
        OwnedCand::new(
            (
                "t-100",
                "CL-100",
                "Refactor PostgreSQL connection pool",
                "Pool sizing",
            ),
            "done",
            json!([]),
            0.0,
        ),
        OwnedCand::new(
            ("t-200", "CL-200", "Unrelated wording", "Other text"),
            "queued",
            json!([]),
            0.0,
        ),
    ];
    let inputs: Vec<_> = owned.iter().map(OwnedCand::as_input).collect();
    let rels = [SeedRel {
        source_task_id: "seed-task",
        target_task_id: "t-200",
        relation: "duplicates",
        required: false,
    }];
    let ranked = rank_candidates(
        (Some("seed-task"), None),
        &sig,
        &inputs,
        &BTreeSet::from(["t-100".into()]),
        &rels,
    );
    let c100 = ranked
        .iter()
        .find(|r| owned[r.index].key == "CL-100")
        .unwrap();
    let c200 = ranked
        .iter()
        .find(|r| owned[r.index].key == "CL-200")
        .unwrap();
    assert_eq!(c100.classification, "related");
    assert_eq!(c200.classification, "likely_duplicate");
}

#[test]
fn decisions_preserve_owner_provenance_and_excerpts_stay_utf8_bounded() {
    let sig = make_tokens("Refine draft ticket into unstarted plan", "", &[]);
    let pins = json!([
        {"id": "p1", "title": "Draft refinement", "body": "Refine every draft ticket and add to an unstarted plan.", "origin": "agent", "revision": 3},
        {"id": "p2", "title": "Owner plan rule", "body": "Owner-verified plan policy for drafts.", "origin": "owner_verified", "revision": 2}
    ]);
    let matched = rank_decisions(&pins, &sig, &BTreeSet::new(), &BTreeSet::new());
    assert_eq!(matched.len(), 2);
    assert!(
        !matched
            .iter()
            .find(|d| d.id == "p1")
            .unwrap()
            .owner_verified
    );
    assert!(
        matched
            .iter()
            .find(|d| d.id == "p2")
            .unwrap()
            .owner_verified
    );
    let (short, trunc) = bound_excerpt("héllo wörld 🌍 extra text", 11);
    assert!(trunc && short == "héllo wörld...");
}

const PRECISION_SEEDS: &[(&str, &str, &str, &str, &str, f64)] = &[
    (
        "sig-1",
        "CL-907",
        "Keep urgent owner directions visible when routine notes flood my_work",
        "Separate blocking owner messages from routine activity updates in my_work.",
        "active",
        0.70,
    ),
    (
        "sig-2",
        "CL-908",
        "Prioritize unread owner directions in session_inbox view",
        "Surface actionable owner directions ahead of routine notifications.",
        "queued",
        0.35,
    ),
    (
        "near-rec",
        "CL-902",
        "Cursor reset recovery for filtered ticket pagination",
        "Completed fix preserving pagination filter state across CURSOR_RESET.",
        "done",
        0.35,
    ),
    (
        "sig-s3",
        "CL-906",
        "Verify stalled S3 PUT uploads on commit recovery",
        "Completed upload reconciliation for stalled managed transfers.",
        "done",
        0.22,
    ),
];

fn precision_corpus() -> Vec<OwnedCand> {
    let mut owned: Vec<_> = PRECISION_SEEDS
        .iter()
        .map(|&(id, key, title, brief, cat, fts)| {
            OwnedCand::new((id, key, title, brief), cat, json!(["Verify target"]), fts)
        })
        .collect();
    for i in 0..8 {
        owned.push(OwnedCand::new(
            (
                &format!("decoy-{i}"),
                &format!("CL-{}", 920 + i),
                &format!("Routine server check and ticket update item {i}"),
                &format!("Standard unrelated subsystem maintenance task {i} for telemetry."),
            ),
            "queued",
            json!(["Pass routine subsystem check"]),
            0.45,
        ));
    }
    owned
}

#[test]
fn multi_term_queries_reject_single_word_near_match_decoys_while_preserving_short_queries() {
    let owned = precision_corpus();
    let inputs: Vec<_> = owned.iter().map(OwnedCand::as_input).collect();
    let q_owner = make_tokens(
        "Keep urgent owner directions visible during routine my_work flood",
        "Prevent low-priority notifications from burying blocking owner messages.",
        &[],
    );
    let keys_owner: Vec<&str> =
        rank_candidates((None, None), &q_owner, &inputs, &BTreeSet::new(), &[])
            .into_iter()
            .map(|r| owned[r.index].key.as_str())
            .collect();
    assert_eq!(keys_owner, vec!["CL-907", "CL-908"]);
    let q_upload = make_tokens(
        "Resume interrupted attachment upload across container broker restart",
        "Reconcile stalled S3 PUT admissions using command_status recovery state.",
        &[],
    );
    let keys_upload: Vec<&str> =
        rank_candidates((None, None), &q_upload, &inputs, &BTreeSet::new(), &[])
            .into_iter()
            .map(|r| owned[r.index].key.as_str())
            .collect();
    assert_eq!(keys_upload, vec!["CL-906"]);
    let short_q = make_tokens("telemetry", "", &[]);
    let short_hits = rank_candidates((None, None), &short_q, &inputs, &BTreeSet::new(), &[]);
    assert!(
        !short_hits.is_empty(),
        "single-term query should still match"
    );
}
