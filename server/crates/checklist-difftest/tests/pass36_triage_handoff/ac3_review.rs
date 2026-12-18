//! AC 3 (initial submissions & independent pass): Submit T1 and T2, prove contributor
//! review-independence refusals (including pre-handoff contributor), pass T1 independently
//! to Done, and provide shared assessment helpers.

use super::ac2_handoff::HandedState;
use super::bootstrap::{TASK_T1, TASK_T2};
use super::env::{Env, PROJECT, Value, json};
use checklist_store_identity::Credentials;

pub(crate) struct PartialInput {
    pub(crate) t1_manifest: String,
    pub(crate) t1_impl_art: (String, String),
    pub(crate) t1_rev_art: (String, String),
    pub(crate) t2_manifest_1: String,
    pub(crate) t2_rr_1: String,
    pub(crate) t2_check_a_art: (String, String),
    pub(crate) t2_check_b1_art: (String, String),
}

pub(crate) async fn run(env: &Env, handed: HandedState) -> PartialInput {
    let (t1_manifest, t1_rr, t1_impl_art) = submit_t1(env, &handed.t1_claim).await;
    let (t2_m1, t2_rr1, t2_check_a_art, t2_check_b1_art) =
        submit_t2_initial(env, &handed.t2_claim_b2).await;
    verify_review_independence_refusals(env, (&t1_manifest, &t1_rr), (&t2_m1, &t2_rr1)).await;
    let t1_rev_art = pass_t1_independently(env, &t1_manifest, &t1_rr).await;
    PartialInput {
        t1_manifest,
        t1_impl_art,
        t1_rev_art,
        t2_manifest_1: t2_m1,
        t2_rr_1: t2_rr1,
        t2_check_a_art,
        t2_check_b1_art,
    }
}

async fn submit_t1(env: &Env, claim: &(String, String)) -> (String, String, (String, String)) {
    let (art_id, sha) = env
        .upload_attachment(
            &env.team.worker_a,
            TASK_T1,
            "t1-impl-report.md",
            b"Alpha unit suite: 42 passed, 0 failed.\n",
        )
        .await;
    let manifest = json!({
        "kind": "artifact",
        "artifact_refs": [{"artifact_id": art_id, "sha256": sha}],
        "checks": [{"name": "alpha_unit", "result": "passed"}]
    });
    let acceptance = json!([{
        "item": 0,
        "evidence_refs": [{"kind": "attachment", "attachment_id": art_id, "sha256": sha}]
    }]);
    let (mf, rr) = submit_work(
        env,
        &env.team.worker_a,
        TASK_T1,
        claim,
        (manifest, acceptance),
    )
    .await;
    (mf, rr, (art_id, sha))
}

async fn submit_t2_initial(
    env: &Env,
    claim: &(String, String),
) -> (String, String, (String, String), (String, String)) {
    let b2 = &env.team.worker_b2;
    let (art_a, sha_a) = env
        .upload_attachment(
            b2,
            TASK_T2,
            "t2-check-a-serialization.log",
            b"core_serialization: PASS (18/18 cases)\n",
        )
        .await;
    let (art_b1, sha_b1) = env
        .upload_attachment(
            b2,
            TASK_T2,
            "t2-check-b-edge-v1.log",
            b"edge_boundary v1: initial run\n",
        )
        .await;
    let manifest = json!({
        "kind": "artifact",
        "artifact_refs": [
            {"artifact_id": art_a, "sha256": sha_a},
            {"artifact_id": art_b1, "sha256": sha_b1}
        ],
        "checks": [
            {"name": "core_serialization", "result": "passed"},
            {"name": "edge_boundary", "result": "passed"}
        ]
    });
    let acceptance = json!([
        {"item": 0, "evidence_refs": [{"kind": "attachment", "attachment_id": art_a, "sha256": sha_a}]},
        {"item": 1, "evidence_refs": [{"kind": "attachment", "attachment_id": art_b1, "sha256": sha_b1}]}
    ]);
    let (mf, rr) = submit_work(env, b2, TASK_T2, claim, (manifest, acceptance)).await;
    (mf, rr, (art_a, sha_a), (art_b1, sha_b1))
}

pub(crate) async fn submit_work(
    env: &Env,
    creds: &Credentials,
    task_id: &str,
    (att, tok): &(String, String),
    (evidence_manifest, acceptance_evidence): (Value, Value),
) -> (String, String) {
    let ctx = env
        .ok(
            creds,
            "task_context",
            json!({"project_id": PROJECT, "task_id": task_id}),
        )
        .await;
    let sub = env
        .ok(
            creds,
            "work_submit",
            json!({
                "project_id": PROJECT, "attempt_id": att, "claim_token": tok,
                "expected_revision": ctx["task"]["revision"],
                "acceptance_revision": ctx["task"]["acceptance_revision"],
                "direction_cursor": ctx["direction_cursor"],
                "evidence_manifest": evidence_manifest,
                "acceptance_evidence": acceptance_evidence
            }),
        )
        .await["data"]
        .clone();
    (
        sub["manifest_id"].as_str().unwrap().to_owned(),
        sub["review_request_ids"][0].as_str().unwrap().to_owned(),
    )
}

async fn verify_review_independence_refusals(
    env: &Env,
    (t1_mf, t1_rr): (&str, &str),
    (t2_mf, t2_rr): (&str, &str),
) {
    assert_review_refused(env, &env.team.worker_a, TASK_T1, t1_rr, t1_mf).await;
    assert_review_refused(env, &env.team.worker_b, TASK_T2, t2_rr, t2_mf).await;
    assert_review_refused(env, &env.team.worker_b2, TASK_T2, t2_rr, t2_mf).await;
}

async fn assert_review_refused(
    env: &Env,
    creds: &Credentials,
    task_id: &str,
    rr_id: &str,
    manifest_id: &str,
) {
    let task = env
        .ok(
            creds,
            "task_get",
            json!({"project_id": PROJECT, "task_id": task_id}),
        )
        .await;
    let code = env
        .err_code(
            creds,
            "work_claim",
            json!({
                "project_id": PROJECT, "task_id": task_id, "phase": "review",
                "expected_revision": task["revision"], "review_request_id": rr_id,
                "target_manifest_id": manifest_id, "gate": "review"
            }),
        )
        .await;
    assert_eq!(
        code, "REVIEW_INDEPENDENCE",
        "contributor must not review {task_id}"
    );
}

async fn pass_t1_independently(env: &Env, manifest: &str, rr_id: &str) -> (String, String) {
    let rev = &env.team.reviewer_r;
    let (claim_id, tok) = env.claim_review(rev, TASK_T1, rr_id, manifest).await;
    let rep = add_reviewer_report(
        env,
        (&claim_id, &tok),
        "T1 independent review report",
        "Independently verified T1 alpha_unit evidence.",
    )
    .await;
    let tmpl = env
        .ok(
            rev,
            "review_prepare_assessment",
            json!({"project_id": PROJECT, "task_id": TASK_T1}),
        )
        .await;
    assert_eq!(tmpl["read_only"], true);
    let ev = json!([{"artifact_id": rep["id"], "sha256": rep["sha256"]}]);
    let mut draft = fill_assessment_base(&tmpl, &tok, &ev, "pass", "T1 verified pass.");
    draft["checks"] = json!([{"name": "alpha_unit", "result": "passed", "evidence_refs": ev}]);
    set_acceptance_results(&mut draft, &["pass"], &ev, &["Verified alpha_unit report."]);
    let rec = env.ok(rev, "review_record", draft).await["data"].clone();
    assert_eq!(rec["verdict"], "pass");
    let t1 = env
        .ok(
            &env.team.coord_b,
            "task_get",
            json!({"project_id": PROJECT, "task_id": TASK_T1}),
        )
        .await;
    assert_eq!(
        t1["status_category"], "done",
        "T1 must complete independently"
    );
    (
        rep["id"].as_str().unwrap().to_owned(),
        rep["sha256"].as_str().unwrap().to_owned(),
    )
}

pub(crate) async fn add_reviewer_report(
    env: &Env,
    (claim_id, tok): (&str, &str),
    title: &str,
    body: &str,
) -> Value {
    env.ok(
        &env.team.reviewer_r,
        "review_evidence_add",
        json!({
            "project_id": PROJECT, "attempt_id": claim_id, "claim_token": tok,
            "title": title, "body": body
        }),
    )
    .await["data"]
        .clone()
}

pub(crate) fn fill_assessment_base(
    tmpl: &Value,
    tok: &str,
    ev: &Value,
    verdict: &str,
    report: &str,
) -> Value {
    let mut draft = tmpl["draft_review"].clone();
    draft["claim_token"] = json!(tok);
    draft["verdict"] = json!(verdict);
    draft["final_report"] = json!(report);
    draft["inspected_images"] = json!([]);
    draft["findings"] = json!([]);
    let assess = draft["review_assessment"].as_object_mut().unwrap();
    assess.insert("evidence_refs".into(), ev.clone());
    assess.insert(
        "all_applicable_project_requirements_assessed".into(),
        json!(true),
    );
    assess.insert("additional_requirements".into(), json!([]));
    for row in assess
        .get_mut("project_requirements")
        .unwrap()
        .as_array_mut()
        .unwrap()
    {
        row["result"] = json!("pass");
        row["rationale"] = json!("Project requirements verified.");
        row["evidence_refs"] = ev.clone();
    }
    draft
}

pub(crate) fn set_acceptance_results(
    draft: &mut Value,
    results: &[&str],
    ev: &Value,
    rationales: &[&str],
) {
    let rows = draft["review_assessment"]["acceptance"]
        .as_array_mut()
        .unwrap();
    assert_eq!(rows.len(), results.len(), "acceptance row count mismatch");
    for ((row, &res), &rat) in rows.iter_mut().zip(results).zip(rationales) {
        row["result"] = json!(res);
        row["rationale"] = json!(rat);
        row["evidence_refs"] = ev.clone();
    }
}
