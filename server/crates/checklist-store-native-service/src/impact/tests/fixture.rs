//! Synthetic fixture builder for pure `work_impact_preview` unit tests (CL-726).

use super::super::db::{
    ActiveAttemptRow, AttachmentRow, BatchMemberRow, CandidateTicketRow, CrossProjectOverlapRow,
    ExpectedRevisionRow, FindingRow, HistoricalScopeRow, HydratedImpactEvidence, LoadedImpact,
    ManifestRow, OpenReviewRequestRow, ProjectFileScopeRow, ProjectHeader, ReviewRow,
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

pub(super) fn build_fixture_loaded() -> LoadedImpact {
    let mut evidence = HydratedImpactEvidence::default();
    seed_fixture_findings_and_reviews(&mut evidence);
    seed_fixture_manifests_and_captures(&mut evidence);
    LoadedImpact {
        header: ProjectHeader {
            key_prefix: "CL".into(),
            revision: 10,
            policy_revision: 3,
        },
        seed_task: None,
        expected_revisions: fixture_expected_revisions(),
        triage_members: BTreeSet::from(["t-shared".into(), "t-unscoped".into()]),
        active_attempts: fixture_attempts(),
        cross_project_overlaps: vec![CrossProjectOverlapRow {
            canonical_path: "/server/crates/checklist-store-native/src/file_scopes.rs".into(),
        }],
        project_file_scopes: fixture_scopes(),
        historical_scopes: vec![HistoricalScopeRow {
            task_id: "t-reg".into(),
            canonical_path: "/server/crates/checklist-store-native/src/file_scopes.rs".into(),
            declared_path: "/server/crates/checklist-store-native/src/file_scopes.rs".into(),
        }],
        active_batches: vec![BatchMemberRow {
            batch_id: "batch-1".into(),
            batch_revision: 1,
            triage_id: Some("tri-1".into()),
            task_id: "t-batch".into(),
            task_key: "CL-103".into(),
            file_scopes: json!([{"path": "server/crates/checklist-store-native/src", "access": "write"}]),
        }],
        open_reviews: fixture_open_reviews(),
        tickets: fixture_tickets(),
        pool_truncated: false,
        evidence,
    }
}

fn fixture_expected_revisions() -> Vec<ExpectedRevisionRow> {
    vec![
        ExpectedRevisionRow {
            id: "t-shared".into(),
            key: "CL-101".into(),
            revision: 4,
            archived: false,
            trashed: false,
            purged: false,
        },
        ExpectedRevisionRow {
            id: "t-trashed".into(),
            key: "CL-888".into(),
            revision: 2,
            archived: false,
            trashed: true,
            purged: false,
        },
    ]
}

fn fixture_scopes() -> Vec<ProjectFileScopeRow> {
    vec![
        ProjectFileScopeRow {
            task_id: "t-shared".into(),
            canonical_path: "/server/crates/checklist-store-native/src/file_scopes.rs".into(),
            declared_path: "/server/crates/checklist-store-native/src/file_scopes.rs".into(),
            active: true,
        },
        ProjectFileScopeRow {
            task_id: "t-disjoint".into(),
            canonical_path: "/apps/web/viewer.js".into(),
            declared_path: "/apps/web/viewer.js".into(),
            active: true,
        },
    ]
}

fn fixture_open_reviews() -> Vec<OpenReviewRequestRow> {
    vec![
        OpenReviewRequestRow {
            review_request_id: "rr-1".into(),
            review_request_revision: 2,
            task_id: "t-shared".into(),
            task_key: "CL-101".into(),
            task_revision: 4,
            acceptance_revision: 2,
            manifest_id: "man-1".into(),
            manifest_revision: 3,
            gate: "review".into(),
            state: "queued".into(),
        },
        OpenReviewRequestRow {
            review_request_id: "rr-disjoint".into(),
            review_request_revision: 1,
            task_id: "t-disjoint".into(),
            task_key: "CL-999".into(),
            task_revision: 1,
            acceptance_revision: 1,
            manifest_id: "man-disj".into(),
            manifest_revision: 1,
            gate: "review".into(),
            state: "queued".into(),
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

fn seed_fixture_findings_and_reviews(ev: &mut HydratedImpactEvidence) {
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

fn seed_fixture_manifests_and_captures(ev: &mut HydratedImpactEvidence) {
    ev.manifests.insert(
        "t-shared".into(),
        vec![ManifestRow {
            id: "man-1".into(),
            task_id: "t-shared".into(),
            revision: 3,
            digest: "a".repeat(64),
            acceptance_revision: 2,
            author_principal: Some("worker-1".into()),
            evidence: json!({
                "source_capture": {"capture_id": "cap-1", "sha256": "b".repeat(64),
                    "instruction_refs": [{"path": "server/crates/checklist-store-native/src/file_scopes.rs"}]},
                "artifact_refs": [{"artifact_id": "att-1", "sha256": "c".repeat(64)}],
                "checks": [{"name": "checklist-store-native-unit", "result": "passed"}],
                "acceptance_evidence": [{"item": 0, "evidence_refs": [
                    {"kind": "carried", "producer": "reviewer-0", "target": "man-0",
                     "sha256": "d".repeat(64), "check_name": "carried_native_gate"}
                ]}]
            }),
        }],
    );
    ev.captures.insert(
        "t-shared".into(),
        vec![SourceCaptureRow {
            id: "cap-1".into(),
            task_id: "t-shared".into(),
            attempt_id: Some("att-1".into()),
            revision: 1,
            state: "verified".into(),
            sha256: Some("b".repeat(64)),
            base_revision: Some("0".repeat(40)),
            acceptance_revision: Some(2),
            instruction_refs: json!([{"path": "server/crates/checklist-store-native/src/file_scopes.rs"}]),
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
