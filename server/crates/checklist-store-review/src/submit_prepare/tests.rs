use super::assemble::{AssembleInput, AttemptSnapshot, assemble};
use super::db::{
    AttachmentRow, BlockingRequestRow, BlockersData, CaptureRow, CheckpointRow, DescendantRow,
    ManagedOriginalRow, PriorManifestRow, PriorReviewRow, ReportProvenance, SOURCE_CAPTURE_FORMAT,
    SourceExecutionRow,
};
use super::format::render;
use serde_json::{Value, json};
use sqlx::types::Uuid;
use std::collections::{BTreeMap, BTreeSet};

const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const SHA_C: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";

fn base_attempt() -> AttemptSnapshot {
    AttemptSnapshot {
        id: "att-1".into(),
        session: Some("sess-impl".into()),
        generation: Some(2),
        details: json!({"workspace_id": "ws-1", "workspace_revision": 4}),
    }
}

fn base_ticket(acceptance: Value) -> Value {
    json!({
        "id": "task-1", "key": "CL-10", "kind": "work", "revision": 5,
        "acceptance_revision": 2, "assigned_owner": false, "tag_ids": [],
        "acceptance": acceptance,
    })
}

fn base_settings() -> Value {
    json!({"policy": {"required_gates": ["review"]}, "pinned_decisions": []})
}

fn empty_blockers() -> BlockersData {
    BlockersData {
        unresolved_directions: Vec::new(),
        blocking_requests: Vec::new(),
        writable_descendants: Vec::new(),
        active_source_executions: Vec::new(),
    }
}

fn native_capture(id: &str, attempt: &str, obj: Uuid, acc_rev: i64) -> CaptureRow {
    CaptureRow {
        id: id.into(),
        parent_id: Some(attempt.into()),
        state: Some("verified".into()),
        created_at: Some("2026-12-17T10:00:00Z".into()),
        details: json!({
            "format": SOURCE_CAPTURE_FORMAT, "sha256": SHA_A, "session_id": "sess-impl",
            "authorization_generation": 2, "workspace_id": "ws-1", "workspace_revision": 4,
            "acceptance_revision": acc_rev, "archive_object_id": obj.to_string(),
            "archive_attachment_id": "att-archive-internal",
        }),
    }
}

fn managed_att(id: &str, name: &str, sha: &str, obj: Uuid) -> (AttachmentRow, ManagedOriginalRow) {
    (
        AttachmentRow {
            id: id.into(), artifact_id: Some(id.into()), name: name.into(),
            mode: "managed".into(), availability: "available".into(), unlinked: false,
            sha256: Some(sha.into()), size: Some(128),
            details: json!({"origin": "worker", "description": "Build v2.4 passed"}),
        },
        ManagedOriginalRow { ref_id: id.into(), object_id: obj, sha256: sha.into(), size: 128 },
    )
}

fn sample_history() -> (Vec<PriorManifestRow>, Vec<PriorReviewRow>, CheckpointRow) {
    let manifests = vec![PriorManifestRow {
        id: "man-old".into(),
        digest: SHA_C.into(),
        details: json!({
            "author_principal": "agent:impl",
            "evidence": {
                "checks": [{"name": "lint", "result": "passed"}],
                "acceptance_evidence": [{"item": 0, "limitation": "Prior round skipped smoke"}],
            }
        }),
    }];
    let reviews = vec![PriorReviewRow {
        id: "rev-old".into(),
        manifest_id: "man-old".into(),
        gate: "review".into(),
        verdict: "reject".into(),
        actor: "agent:rev".into(),
        details: json!({"checks": [{"name": "unit_old", "result": "passed"}]}),
    }];
    let ckpt = CheckpointRow {
        id: "ckpt-1".into(),
        created_at: Some("2026-12-17T10:05:00Z".into()),
        details: json!({
            "evidence_refs": [{"kind": "check", "name": "cargo_test"}],
            "open_issues": [{"summary": "Manual smoke pending", "severity": "non_blocking"}],
        }),
    };
    (manifests, reviews, ckpt)
}

fn sample_blockers() -> BlockersData {
    BlockersData {
        unresolved_directions: vec![json!({"id": "dir-1"})],
        blocking_requests: vec![BlockingRequestRow {
            id: "hr-1".into(), state: "pending".into(), revision: 1,
            title: "Need owner input".into(), created_at: None,
        }],
        writable_descendants: vec![DescendantRow {
            id: "child-1".into(), session_id: Some("sess-child".into()),
            principal: Some("agent:child".into()), parent_attempt_id: Some("att-1".into()),
        }],
        active_source_executions: vec![SourceExecutionRow {
            id: "exec-1".into(), parent_id: Some("att-1".into()), state: Some("running".into()),
        }],
    }
}

#[test]
fn stale_captures_and_contributor_reports_are_flagged_and_checks_never_inferred() {
    let (obj_fresh, obj_stale, obj_att) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let ticket = base_ticket(json!([
        {"text": "Unit suite passes", "required_proof": ["test"]},
        {"text": "Installed check passes", "required_proof": ["installed"]},
        {"text": "Owner sign-off", "required_proof": ["owner"]},
    ]));
    let (settings, attempt) = (base_settings(), base_attempt());
    let captures = vec![
        native_capture("cap-fresh", "att-1", obj_fresh, 2),
        native_capture("cap-old-attempt", "att-0", obj_stale, 2),
        native_capture("cap-old-rev", "att-1", obj_stale, 1),
    ];
    let upload_revs = BTreeMap::from([(obj_fresh, Some(5)), (obj_stale, Some(4))]);
    let verified = BTreeSet::from(["cap-fresh".into()]);
    let (mut contrib_att, contrib_orig) = managed_att("att-contrib", "runner.txt", SHA_B, obj_att);
    contrib_att.details["evidence_class"] = json!("check_runner_report");
    let attachments = vec![contrib_att];
    let originals = BTreeMap::from([("att-contrib".into(), vec![contrib_orig])]);
    let provenance = BTreeMap::from([(
        "att-contrib".into(),
        ReportProvenance {
            independent: false, contributor_uploaded: true,
            session: "sess-impl".into(), principal: "agent:impl".into(),
            build_id: Some("v2.4".into()),
        },
    )]);
    let (manifests, reviews, ckpt) = sample_history();
    let assembled = assemble(&AssembleInput {
        ticket: &ticket, settings: &settings, attempt: &attempt, captures: &captures,
        upload_revisions: &upload_revs, verified_captures: &verified, attachments: &attachments,
        managed_originals: &originals, provenance: &provenance, checkpoint: Some(&ckpt),
        prior_manifests: &manifests, prior_reviews: &reviews, owner_approval_verified: false,
    }).unwrap();
    let reply = render("proj-1", &ticket, &attempt, &assembled, &empty_blockers(), "cur-1".into());
    assert_stale_and_history_reply(&reply);
}

fn assert_stale_and_history_reply(reply: &Value) {
    assert_stale_draft_header(reply);
    assert_stale_summary_and_reasons(reply);
}

fn assert_stale_draft_header(reply: &Value) {
    assert_eq!(reply["read_only"], true);
    assert_eq!(reply["submission_effect"], false);
    assert_eq!(reply["claim_token_omitted"], true);
    assert_eq!(reply["ready_to_submit"], false);
    assert!(reply["draft_submission"].get("claim_token").is_none());
    assert_eq!(reply["draft_submission"]["evidence_manifest"]["source_capture"]["capture_id"], "cap-fresh");
    assert_eq!(reply["draft_submission"]["evidence_manifest"]["checks"], json!([]));
}

fn assert_stale_summary_and_reasons(reply: &Value) {
    assert_eq!(reply["evidence_summary"]["newly_run_checks"][0]["name"], "cargo_test");
    assert_eq!(reply["evidence_summary"]["newly_run_checks"][0]["result"], Value::Null);
    assert_eq!(reply["evidence_summary"]["newly_run_checks"][0]["inferred_pass"], false);
    assert_eq!(reply["evidence_summary"]["carried_passes"].as_array().unwrap().len(), 2);
    assert_eq!(reply["evidence_summary"]["limitations"].as_array().unwrap().len(), 2);
    let reasons: Vec<_> = reply["stale_evidence"].as_array().unwrap()
        .iter().filter_map(|row| row["reason"].as_str()).collect();
    assert!(reasons.contains(&"capture_attempt_mismatch"));
    assert!(reasons.contains(&"acceptance_changed"));
    assert!(reasons.contains(&"contributor_report_not_independent"));
    assert_eq!(reply["missing_proof"].as_array().unwrap().len(), 3);
}

#[test]
fn unambiguous_independent_runner_and_clean_blockers_yield_roundtrip_ready_draft() {
    let (obj_cap, obj_rep) = (Uuid::new_v4(), Uuid::new_v4());
    let ticket = base_ticket(json!([{"text": "Installed check passes", "required_proof": ["installed"]}]));
    let (settings, attempt) = (base_settings(), base_attempt());
    let captures = vec![native_capture("cap-1", "att-1", obj_cap, 2)];
    let upload_revs = BTreeMap::from([(obj_cap, Some(5))]);
    let verified = BTreeSet::from(["cap-1".into()]);
    let (rep_att, rep_orig) = managed_att("att-rep", "runner.txt", SHA_B, obj_rep);
    let attachments = vec![rep_att];
    let originals = BTreeMap::from([("att-rep".into(), vec![rep_orig])]);
    let provenance = BTreeMap::from([(
        "att-rep".into(),
        ReportProvenance {
            independent: true, contributor_uploaded: false,
            session: "sess-runner".into(), principal: "agent:runner".into(),
            build_id: Some("v2.4".into()),
        },
    )]);
    let assembled = assemble(&AssembleInput {
        ticket: &ticket, settings: &settings, attempt: &attempt, captures: &captures,
        upload_revisions: &upload_revs, verified_captures: &verified, attachments: &attachments,
        managed_originals: &originals, provenance: &provenance, checkpoint: None,
        prior_manifests: &[], prior_reviews: &[], owner_approval_verified: false,
    }).unwrap();
    let reply = render("proj-1", &ticket, &attempt, &assembled, &empty_blockers(), "cur-2".into());
    assert_eq!(reply["ready_to_submit"], true);
    assert_eq!(reply["missing_proof"], json!([]));
    assert_eq!(reply["draft_submission"]["evidence_manifest"]["installed_build_id"], "v2.4");
    assert_eq!(reply["draft_submission"]["acceptance_evidence"][0]["observation"], "installed");
    assert_eq!(reply["draft_submission"]["acceptance_evidence"][0]["evidence_refs"][0]["kind"], "check_runner_report");
    assert_eq!(reply["attachment_modes_and_limits"]["managed"]["max_bytes"], 524_288_000);
    assert!(reply.get("council").is_none());
    let mut required = ticket;
    required["acceptance"][0]["required_council"] = json!("mini");
    let draft = render("proj-1", &required, &attempt, &assembled, &empty_blockers(), "cur-2".into());
    assert_eq!(draft["ready_to_submit"], false);
    assert_eq!(draft["council"]["required_profile"], "mini");
    let mut pending = attempt;
    pending.details["council"] = json!({"request_id":"pending", "request":{"profile":"mini"}});
    let draft = render("proj-1", &required, &pending, &assembled, &empty_blockers(), "cur-2".into());
    assert_eq!(draft["council"]["round"], pending.details["council"]);
    assert!(draft["draft_submission"]["evidence_manifest"].get("council").is_none());
}

#[test]
fn uncertain_multi_item_matches_stay_unselected_and_blockers_prevent_ready() {
    let (obj_a, obj_b) = (Uuid::new_v4(), Uuid::new_v4());
    let ticket = base_ticket(json!(["First criterion", "Second criterion"]));
    let settings = base_settings();
    let mut attempt = base_attempt();
    attempt.details["pending_policy_revision"] = json!(9);
    let (att_a, orig_a) = managed_att("att-a", "a.log", SHA_A, obj_a);
    let (att_b, orig_b) = managed_att("att-b", "b.log", SHA_B, obj_b);
    let attachments = vec![att_a, att_b];
    let originals = BTreeMap::from([("att-a".into(), vec![orig_a]), ("att-b".into(), vec![orig_b])]);
    let assembled = assemble(&AssembleInput {
        ticket: &ticket, settings: &settings, attempt: &attempt, captures: &[],
        upload_revisions: &BTreeMap::new(), verified_captures: &BTreeSet::new(),
        attachments: &attachments, managed_originals: &originals, provenance: &BTreeMap::new(),
        checkpoint: None, prior_manifests: &[], prior_reviews: &[], owner_approval_verified: false,
    }).unwrap();
    let reply = render("proj-1", &ticket, &attempt, &assembled, &sample_blockers(), "cur-3".into());
    assert_eq!(reply["ready_to_submit"], false);
    assert_eq!(reply["draft_submission"]["acceptance_evidence"][0]["evidence_refs"], json!([]));
    assert_eq!(reply["draft_submission"]["acceptance_evidence"][1]["evidence_refs"], json!([]));
    assert_eq!(reply["uncertain_matches"].as_array().unwrap().len(), 2);
    assert_eq!(reply["uncertain_matches"][0]["selected"], false);
    assert_eq!(reply["blockers"]["unresolved_directions"].as_array().unwrap().len(), 1);
    assert_eq!(reply["blockers"]["blocking_requests"].as_array().unwrap().len(), 1);
    assert_eq!(reply["blockers"]["writable_descendants"].as_array().unwrap().len(), 1);
    assert_eq!(reply["blockers"]["active_source_executions"].as_array().unwrap().len(), 1);
    assert_eq!(reply["blockers"]["policy_blockers"][0]["code"], "POLICY_ACK_REQUIRED");
}
