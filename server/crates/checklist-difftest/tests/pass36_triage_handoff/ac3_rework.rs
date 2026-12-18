//! AC 3 (partial review, failed-only rework & carried recheck): Return T2 on one failing
//! check while another passes, rework only T2 carrying the passing check forward, re-review
//! to Done resolving the round-1 blocking finding, and send deduplicated completion notices.

use super::ac2_notices;
use super::ac3_review::{
    PartialInput, add_reviewer_report, fill_assessment_base, set_acceptance_results, submit_work,
};
use super::bootstrap::{TASK_T1, TASK_T2, TASK_T5, TRIAGE_MAIN};
use super::env::{Env, PROJECT, Value, json};

pub(crate) struct ReviewedState {
    pub(crate) t1_manifest: String,
    pub(crate) t1_impl_art: (String, String),
    pub(crate) t1_rev_art: (String, String),
    pub(crate) t2_manifest_1: String,
    pub(crate) t2_manifest_2: String,
    pub(crate) t2_check_a_art: (String, String),
    pub(crate) t2_check_b1_art: (String, String),
    pub(crate) t2_check_b2_art: (String, String),
    pub(crate) t2_rev1_art: (String, String),
    pub(crate) t2_rev2_art: (String, String),
    pub(crate) cursor_after_partial: String,
}

pub(crate) async fn run(env: &Env, input: PartialInput) -> ReviewedState {
    let t2_rev1_art = reject_t2_partial(env, &input.t2_manifest_1, &input.t2_rr_1).await;
    let cursor_after_partial = verify_intermediate_outcome(env).await;
    let (t2_m2, t2_rr2, t2_check_b2_art) =
        rework_t2_failed_only(env, &input.t2_manifest_1, &input.t2_check_a_art.1).await;
    let t2_rev2_art = pass_t2_recheck_with_carried(
        env,
        (&input.t2_manifest_1, &t2_m2, &t2_rr2),
        &input.t2_check_a_art.1,
    )
    .await;
    ac2_notices::send_and_dedup_t2_notice(
        env,
        "completion",
        "evt-t2-complete-1",
        "T2 completed Done after failed-only recheck.",
        2,
    )
    .await;
    ReviewedState {
        t1_manifest: input.t1_manifest,
        t1_impl_art: input.t1_impl_art,
        t1_rev_art: input.t1_rev_art,
        t2_manifest_1: input.t2_manifest_1,
        t2_manifest_2: t2_m2,
        t2_check_a_art: input.t2_check_a_art,
        t2_check_b1_art: input.t2_check_b1_art,
        t2_check_b2_art,
        t2_rev1_art,
        t2_rev2_art,
        cursor_after_partial,
    }
}

async fn reject_t2_partial(env: &Env, manifest: &str, rr_id: &str) -> (String, String) {
    let rev = &env.team.reviewer_r;
    let (claim_id, tok) = env.claim_review(rev, TASK_T2, rr_id, manifest).await;
    let rep = add_reviewer_report(
        env,
        (&claim_id, &tok),
        "T2 round-1 partial review report",
        "core_serialization passed; edge_boundary failed on empty payload.",
    )
    .await;
    let tmpl = env
        .ok(
            rev,
            "review_prepare_assessment",
            json!({"project_id": PROJECT, "task_id": TASK_T2}),
        )
        .await;
    let draft = build_partial_reject_draft(&tmpl, &tok, &rep);
    let rec = env.ok(rev, "review_record", draft).await["data"].clone();
    assert_eq!(rec["verdict"], "reject");
    assert_t1_done_t2_returned(env).await;
    (
        rep["id"].as_str().unwrap().to_owned(),
        rep["sha256"].as_str().unwrap().to_owned(),
    )
}

fn build_partial_reject_draft(tmpl: &Value, tok: &str, rep: &Value) -> Value {
    let ev = json!([{"artifact_id": rep["id"], "sha256": rep["sha256"]}]);
    let mut draft = fill_assessment_base(
        tmpl,
        tok,
        &ev,
        "reject",
        "Partial review: core_serialization passed, edge_boundary failed.",
    );
    draft["reason"] = json!("edge_boundary failed on empty payload; core_serialization passed");
    draft["checks"] = json!([
        {"name": "core_serialization", "result": "passed", "evidence_refs": ev},
        {"name": "edge_boundary", "result": "failed", "evidence_refs": ev}
    ]);
    draft["findings"] = json!([{
        "client_ref": "t2-edge-empty",
        "severity": "blocking",
        "category": "correctness",
        "description": "edge_boundary validation fails on empty payload",
        "evidence_refs": ev
    }]);
    set_acceptance_results(
        &mut draft,
        &["pass", "fail"],
        &ev,
        &[
            "core_serialization verified passing.",
            "edge_boundary failed on empty payload; rework required.",
        ],
    );
    draft
}

async fn assert_t1_done_t2_returned(env: &Env) {
    let t1 = env
        .ok(
            &env.team.coord_b,
            "task_get",
            json!({"project_id": PROJECT, "task_id": TASK_T1}),
        )
        .await;
    let t2 = env
        .ok(
            &env.team.coord_b,
            "task_get",
            json!({"project_id": PROJECT, "task_id": TASK_T2}),
        )
        .await;
    assert_eq!(
        t1["status_category"], "done",
        "T1 must stay Done when T2 is rejected"
    );
    assert_eq!(
        t2["status_category"], "queued",
        "rejected T2 must return to queued (ready for rework): {t2}"
    );
}

async fn verify_intermediate_outcome(env: &Env) -> String {
    let out = env
        .ok(
            &env.team.coord_b,
            "triage_outcome",
            json!({"project_id": PROJECT, "triage_id": TRIAGE_MAIN}),
        )
        .await;
    assert_eq!(out["summary"]["done"], 1, "only T1 done so far: {out}");
    assert_eq!(
        out["summary"]["returned_for_implementation"], 1,
        "T2 returned: {out}"
    );
    assert_eq!(out["buckets"]["done"][0]["task_id"], TASK_T1);
    assert_eq!(
        out["buckets"]["returned_for_implementation"][0]["task_id"],
        TASK_T2
    );
    let t5_unblocked = out["newly_eligible_work"]
        .as_array()
        .unwrap()
        .iter()
        .any(|w| w["task_id"] == TASK_T5);
    assert!(
        !t5_unblocked,
        "T5 must stay blocked until T2 is also Done: {out}"
    );
    out["snapshot_cursor"].as_str().unwrap().to_owned()
}

async fn rework_t2_failed_only(
    env: &Env,
    prior_manifest: &str,
    carried_sha: &str,
) -> (String, String, (String, String)) {
    let b2 = &env.team.worker_b2;
    let claim = reclaim_t2_as_worker_b2(env).await;
    let (art_b2, sha_b2) = env
        .upload_attachment(
            b2,
            TASK_T2,
            "t2-check-b-edge-v2-fix.log",
            b"edge_boundary v2: empty payload guarded, PASS (12/12 cases)\n",
        )
        .await;
    let manifest = json!({
        "kind": "artifact",
        "artifact_refs": [{"artifact_id": art_b2, "sha256": sha_b2}],
        "checks": [{"name": "edge_boundary", "result": "passed"}]
    });
    let acceptance = json!([
        {
            "item": 0,
            "evidence_refs": [{
                "kind": "carried", "producer": b2.issuer_id, "target": prior_manifest,
                "sha256": carried_sha, "check_name": "core_serialization"
            }]
        },
        {
            "item": 1,
            "evidence_refs": [{"kind": "attachment", "attachment_id": art_b2, "sha256": sha_b2}]
        }
    ]);
    let (m2, rr2) = submit_work(env, b2, TASK_T2, &claim, (manifest, acceptance)).await;
    assert_ne!(
        m2, prior_manifest,
        "rework must produce a fresh target manifest"
    );
    (m2, rr2, (art_b2, sha_b2))
}

async fn reclaim_t2_as_worker_b2(env: &Env) -> (String, String) {
    let b2 = &env.team.worker_b2;
    let t2 = env
        .ok(
            b2,
            "task_get",
            json!({"project_id": PROJECT, "task_id": TASK_T2}),
        )
        .await;
    let reclaim = env
        .ok(
            b2,
            "work_claim",
            json!({
                "project_id": PROJECT, "task_id": TASK_T2,
                "phase": "implementation", "expected_revision": t2["revision"]
            }),
        )
        .await["data"]
        .clone();
    (
        reclaim["id"].as_str().unwrap().to_owned(),
        reclaim["claim_token"].as_str().unwrap().to_owned(),
    )
}

async fn pass_t2_recheck_with_carried(
    env: &Env,
    (m1, m2, rr2): (&str, &str, &str),
    carried_sha: &str,
) -> (String, String) {
    let rev = &env.team.reviewer_r;
    let (claim_id, tok) = env.claim_review(rev, TASK_T2, rr2, m2).await;
    let rep = add_reviewer_report(
        env,
        (&claim_id, &tok),
        "T2 round-2 failed-only recheck report",
        "edge_boundary now passes; core_serialization carried unchanged from M1.",
    )
    .await;
    let tmpl = env
        .ok(
            rev,
            "review_prepare_assessment",
            json!({"project_id": PROJECT, "task_id": TASK_T2}),
        )
        .await;
    assert_carried_candidate(&tmpl["prior_target_status"], m1, carried_sha);
    let finding_id = load_open_finding_id(env, rr2, m2).await;
    let draft = build_recheck_pass_draft(&tmpl, &tok, &rep, &finding_id);
    let rec = env.ok(rev, "review_record", draft).await["data"].clone();
    assert_eq!(rec["verdict"], "pass");
    let t2 = env
        .ok(
            &env.team.coord_b,
            "task_get",
            json!({"project_id": PROJECT, "task_id": TASK_T2}),
        )
        .await;
    assert_eq!(
        t2["status_category"], "done",
        "T2 must complete to Done after recheck pass"
    );
    (
        rep["id"].as_str().unwrap().to_owned(),
        rep["sha256"].as_str().unwrap().to_owned(),
    )
}

fn assert_carried_candidate(prior: &Value, m1: &str, carried_sha: &str) {
    assert_eq!(prior["prior_verdict_manifest_id"], m1, "{prior}");
    let found = prior["carried_check_candidates"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| {
            c["sha256"] == carried_sha
                && c["check_name"] == "core_serialization"
                && c["requires_individual_justification"] == true
        });
    assert!(
        found,
        "carried_check_candidates must include core_serialization: {prior}"
    );
}

async fn load_open_finding_id(env: &Env, rr_id: &str, manifest_id: &str) -> String {
    let rctx = env
        .ok(
            &env.team.reviewer_r,
            "review_context",
            json!({
                "project_id": PROJECT, "task_id": TASK_T2,
                "review_request_id": rr_id, "target_manifest_id": manifest_id, "gate": "review"
            }),
        )
        .await;
    rctx["findings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["state"] == "open")
        .expect("round-1 blocking finding must remain open")["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn build_recheck_pass_draft(tmpl: &Value, tok: &str, rep: &Value, finding_id: &str) -> Value {
    let ev = json!([{"artifact_id": rep["id"], "sha256": rep["sha256"]}]);
    let mut draft = fill_assessment_base(
        tmpl,
        tok,
        &ev,
        "pass",
        "Failed-only recheck passed for edge_boundary; core_serialization carried.",
    );
    draft["checks"] = json!([{"name": "edge_boundary", "result": "passed", "evidence_refs": ev}]);
    draft["finding_resolutions"] = json!([{
        "finding_id": finding_id,
        "disposition": "resolved",
        "evidence_refs": ev,
        "reason": "Verified edge_boundary empty-payload fix in M2 failed-only recheck."
    }]);
    set_acceptance_results(
        &mut draft,
        &["pass", "pass"],
        &ev,
        &[
            "Carried core_serialization from M1; rework only touched empty-payload edge path.",
            "Fresh edge_boundary recheck passed on M2.",
        ],
    );
    draft
}
