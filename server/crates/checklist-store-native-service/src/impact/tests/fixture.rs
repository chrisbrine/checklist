//! Synthetic fixture builder for pure `work_impact_preview` unit tests (CL-726).

use super::super::db::{
    ActiveAttemptRow, AttachmentRow, BatchMemberRow, CandidateTicketRow, CrossProjectOverlapRow,
    ExpectedRevisionRow, FindingRow, HistoricalScopeRow, HydratedImpactEvidence, LoadedImpact,
    ManifestRow, OpenReviewRequestRow, ProjectFileScopeRow, ProjectHeader, RelationRow, ReviewRow,
    SourceCaptureRow,
};
use serde_json::{Value, json};
use std::collections::BTreeSet;

fn ticket(
    id: &str,
    key: &str,
    (kind, cat): (&str, &str),
    (title, brief, acc): (&str, &str, Value),
) -> CandidateTicketRow {
    CandidateTicketRow {
        id: id.into(),
        key: key.into(),
        title: title.into(),
        brief: brief.into(),
        epic_id: Some("e1".into()),
        epic_key: Some("CL-E1".into()),
        kind: kind.into(),
        readiness: "ready".into(),
        revision: 4,
        acceptance_revision: 2,
        current_manifest_id: (id == "t-shared").then(|| "man-1".into()),
        status_name: cat.into(),
        status_category: cat.into(),
        acceptance: acc,
    }
}

fn review_req(
    id: &str,
    (tid, key, rev, acc): (&str, &str, i64, i64),
    mid: &str,
) -> OpenReviewRequestRow {
    OpenReviewRequestRow {
        review_request_id: id.into(),
        review_request_revision: rev,
        task_id: tid.into(),
        task_key: key.into(),
        task_revision: rev,
        acceptance_revision: acc,
        manifest_id: mid.into(),
        manifest_revision: rev,
        gate: "review".into(),
        state: "queued".into(),
    }
}

fn manifest(id: &str, tid: &str, rev: i64, acc: i64, ch: &str, evidence: Value) -> ManifestRow {
    ManifestRow {
        id: id.into(),
        task_id: tid.into(),
        revision: rev,
        digest: ch.repeat(64),
        acceptance_revision: acc,
        author_principal: Some("worker-1".into()),
        evidence,
    }
}

fn capture(id: &str, tid: &str, att: Option<&str>, acc: i64, ch: &str) -> SourceCaptureRow {
    SourceCaptureRow {
        id: id.into(),
        task_id: tid.into(),
        attempt_id: att.map(str::to_owned),
        revision: 1,
        state: "verified".into(),
        sha256: Some(ch.repeat(64)),
        base_revision: Some("0".repeat(40)),
        acceptance_revision: Some(acc),
        instruction_refs: json!([{"path": "AGENTS.md"}]),
    }
}

pub(super) fn build_fixture_loaded() -> LoadedImpact {
    let mut evidence = HydratedImpactEvidence::default();
    seed_findings_and_reviews(&mut evidence);
    seed_manifests_and_captures(&mut evidence);
    LoadedImpact {
        header: ProjectHeader {
            key_prefix: "CL".into(),
            revision: 10,
            policy_revision: 3,
        },
        seed_task: None,
        expected_revisions: vec![ExpectedRevisionRow {
            id: "t-shared".into(),
            key: "CL-101".into(),
            revision: 4,
            archived: false,
        }],
        triage_members: BTreeSet::from([
            "t-shared".into(),
            "t-unscoped".into(),
            "t-unscoped-rev".into(),
        ]),
        active_attempts: fixture_attempts(),
        cross_project_overlaps: vec![CrossProjectOverlapRow {
            canonical_path: "/server/crates/checklist-store-native/src/file_scopes.rs".into(),
        }],
        // Omit t-shared here so tests verify profiles.rs merges loaded.active_attempts.
        project_file_scopes: vec![ProjectFileScopeRow {
            task_id: "t-disjoint".into(),
            canonical_path: "/apps/web/viewer.js".into(),
            declared_path: "/apps/web/viewer.js".into(),
            active: true,
        }],
        historical_scopes: vec![HistoricalScopeRow {
            task_id: "t-reg".into(),
            canonical_path: "/server/crates/checklist-store-native/src/file_scopes.rs".into(),
            declared_path: "/server/crates/checklist-store-native/src/file_scopes.rs".into(),
        }],
        active_batches: fixture_batches(),
        open_reviews: vec![
            review_req("rr-1", ("t-shared", "CL-101", 2, 2), "man-1"),
            review_req(
                "rr-unscoped",
                ("t-unscoped-rev", "CL-104", 1, 2),
                "man-unscoped",
            ),
            review_req("rr-disjoint", ("t-disjoint", "CL-999", 1, 2), "man-disj"),
        ],
        tickets: fixture_tickets(),
        pool_truncated: false,
        scope_truncated: false,
        evidence,
    }
}

fn fixture_batches() -> Vec<BatchMemberRow> {
    vec![
        BatchMemberRow {
            batch_id: "batch-1".into(),
            batch_revision: 1,
            triage_id: Some("tri-1".into()),
            task_id: "t-batch".into(),
            task_key: "CL-103".into(),
            file_scopes: json!([{"path": "server/crates/checklist-store-native/src", "access": "write"}]),
        },
        BatchMemberRow {
            batch_id: "batch-dup".into(),
            batch_revision: 1,
            triage_id: Some("tri-1".into()),
            task_id: "t-shared".into(),
            task_key: "CL-101".into(),
            file_scopes: json!([{"path": "server/crates/checklist-store-native/src/file_scopes.rs", "access": "write"}]),
        },
    ]
}

fn fixture_tickets() -> Vec<CandidateTicketRow> {
    vec![
        ticket(
            "t-shared",
            "CL-101",
            ("work", "active"),
            (
                "Harden file_scopes",
                "Update file_scopes verification",
                json!(["Verify file_scopes rejects escapes"]),
            ),
        ),
        ticket(
            "t-reg",
            "CL-100",
            ("bug", "done"),
            (
                "Fix regression in file_scopes",
                "Previous regression in symlink handling",
                json!(["Block symlink escape"]),
            ),
        ),
        ticket(
            "t-unscoped",
            "CL-102",
            ("work", "active"),
            ("General cleanup", "Cleanup work", json!(["Finish cleanup"])),
        ),
        ticket(
            "t-unscoped-rev",
            "CL-104",
            ("work", "review"),
            (
                "Pending triage audit",
                "Submitted without path metadata.",
                json!(["Audit passes"]),
            ),
        ),
        ticket(
            "t-linked",
            "CL-105",
            ("work", "active"),
            (
                "Downstream follow-up",
                "Depends on upstream ticket",
                json!(["Keep downstream green"]),
            ),
        ),
        ticket(
            "t-disjoint",
            "CL-999",
            ("work", "review"),
            (
                "Web viewer layout",
                "Adjust viewer CSS",
                json!(["Keep sidebar aligned"]),
            ),
        ),
    ]
}

fn seed_findings_and_reviews(ev: &mut HydratedImpactEvidence) {
    ev.findings.insert(
        "t-reg".into(),
        vec![FindingRow {
            id: "find-1".into(),
            task_id: "t-reg".into(),
            revision: 2,
            gate: "review".into(),
            severity: "blocking".into(),
            state: "resolved".into(),
            body: "Symlink escape in file_scopes.rs allowed cross-root lock.".into(),
        }],
    );
    ev.findings.insert(
        "t-linked".into(),
        vec![FindingRow {
            id: "find-linked".into(),
            task_id: "t-linked".into(),
            revision: 1,
            gate: "review".into(),
            severity: "advice".into(),
            state: "open".into(),
            body: "Check ordering constraint.".into(),
        }],
    );
    ev.relations.insert(
        "t-linked".into(),
        vec![RelationRow {
            id: "rel-1".into(),
            revision: 1,
            owner_task_id: "t-linked".into(),
            relation: "depends_on".into(),
            other_task_id: "t-shared".into(),
            other_key: "CL-101".into(),
        }],
    );
    ev.reviews.insert(
        "t-reg".into(),
        vec![ReviewRow {
            id: "rev-fail".into(),
            task_id: "t-reg".into(),
            revision: 3,
            manifest_id: "man-old".into(),
            actor: "reviewer-1".into(),
            gate: "review".into(),
            verdict: "reject".into(),
            blocked_on: None,
            reason: Some("Regression on file_scopes verification".into()),
            checks: json!([{"name": "native_file_scope_suite", "result": "passed"}]),
        }],
    );
}

fn seed_manifests_and_captures(ev: &mut HydratedImpactEvidence) {
    ev.manifests.insert("t-shared".into(), vec![manifest("man-1", "t-shared", 3, 2, "a", json!({
        "source_capture": {"capture_id": "cap-1", "sha256": "b".repeat(64), "instruction_refs": [{"path": "AGENTS.md"}]},
        "artifact_refs": [{"artifact_id": "att-1", "sha256": "c".repeat(64)}],
        "checks": [{"name": "checklist-store-native-unit", "result": "passed"}],
        "acceptance_evidence": [{"item": 0, "evidence_refs": [
            {"kind": "carried", "producer": "reviewer-0", "target": "man-0", "sha256": "d".repeat(64), "check_name": "carried_native_gate"}
        ]}]
    }))]);
    ev.manifests.insert("t-unscoped-rev".into(), vec![manifest("man-unscoped", "t-unscoped-rev", 1, 2, "e", json!({
        "source_capture": {"capture_id": "cap-unscoped", "sha256": "e".repeat(64), "instruction_refs": [{"path": "AGENTS.md"}]},
        "checks": [{"name": "unscoped_suite", "result": "passed"}]
    }))]);
    ev.manifests.insert("t-disjoint".into(), vec![manifest("man-disj", "t-disjoint", 1, 2, "f", json!({
        "source_capture": {"capture_id": "cap-disj", "sha256": "f".repeat(64), "instruction_refs": [{"path": "AGENTS.md"}]},
        "artifact_refs": [{"artifact_id": "att-cited-name", "sha256": "f".repeat(64)}],
        "checks": [{"name": "unique_check_target_suite", "result": "passed"}]
    }))]);
    ev.manifests.insert("t-linked".into(), vec![manifest("man-linked", "t-linked", 1, 2, "9", json!({
        "source_capture": {"capture_id": "cap-linked", "sha256": "9".repeat(64), "instruction_refs": [{"path": "AGENTS.md"}]}
    }))]);
    ev.captures.insert(
        "t-shared".into(),
        vec![capture("cap-1", "t-shared", Some("att-1"), 2, "b")],
    );
    ev.captures.insert(
        "t-unscoped-rev".into(),
        vec![capture("cap-unscoped", "t-unscoped-rev", None, 2, "e")],
    );
    ev.attachments.insert(
        "t-disjoint".into(),
        vec![AttachmentRow {
            id: "att-cited-name".into(),
            task_id: "t-disjoint".into(),
            revision: 1,
            artifact_id: Some("att-cited-name".into()),
            name: "unique_check_target-log.txt".into(),
            mode: "managed".into(),
            sha256: Some("f".repeat(64)),
        }],
    );
    ev.attachments.insert(
        "t-shared".into(),
        vec![AttachmentRow {
            id: "att-1".into(),
            task_id: "t-shared".into(),
            revision: 1,
            artifact_id: Some("att-1".into()),
            name: "file_scopes-proof.txt".into(),
            mode: "managed".into(),
            sha256: Some("c".repeat(64)),
        }],
    );
}

fn fixture_attempts() -> Vec<ActiveAttemptRow> {
    let host = "/Users/chris/repo/server/crates/checklist-store-native/src/file_scopes.rs";
    vec![
        ActiveAttemptRow {
            attempt_id: "att-1".into(),
            attempt_revision: 2,
            task_id: "t-shared".into(),
            task_key: "CL-101".into(),
            phase: "implementation".into(),
            session_id: Some("sess-1".into()),
            review_request_id: None,
            canonical_path: host.into(),
            declared_path: host.into(),
            permission: "write".into(),
            has_reservation: true,
        },
        ActiveAttemptRow {
            attempt_id: "att-unscoped".into(),
            attempt_revision: 1,
            task_id: "t-unscoped".into(),
            task_key: "CL-102".into(),
            phase: "implementation".into(),
            session_id: Some("sess-2".into()),
            review_request_id: None,
            canonical_path: String::new(),
            declared_path: String::new(),
            permission: String::new(),
            has_reservation: false,
        },
        ActiveAttemptRow {
            attempt_id: "att-rev".into(),
            attempt_revision: 1,
            task_id: "t-shared".into(),
            task_key: "CL-101".into(),
            phase: "review".into(),
            session_id: Some("sess-rev".into()),
            review_request_id: Some("rr-1".into()),
            canonical_path: String::new(),
            declared_path: String::new(),
            permission: String::new(),
            has_reservation: false,
        },
    ]
}
