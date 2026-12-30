//! Live PostgreSQL 19 verification for Symptom 5 (partial review return):
//! passing sibling completes Done independently, failed-only rework carries passing
//! checks forward via `carried_check_candidates`, review independence refuses
//! contributors, and implementation-side returns allow scope-free `work_claim`.

use super::harness::{
    RecoveryEnv, TASK_PARTIAL, TASK_PASS, TASK_RETURN, TRIAGE_ID, assert_no_secret_exposure,
};
use crate::suite_pass40_cl731::identity_fixture::PROJECT;
use checklist_store_identity::Credentials;
use serde_json::{Value, json};

pub(crate) async fn run_partial_review_return_and_carried_recheck(env: &RecoveryEnv) {
    env.ok(
        &env.coordinator,
        "triage_orchestrate",
        json!({
            "project_id": PROJECT, "triage_id": TRIAGE_ID,
            "expected_revision": 1, "action": "start"
        }),
    )
    .await;
    for (idx, task) in [TASK_PASS, TASK_PARTIAL, TASK_RETURN]
        .into_iter()
        .enumerate()
    {
        env.ok(
            &env.coordinator,
            "group_membership",
            json!({
                "project_id": PROJECT, "group_id": TRIAGE_ID, "task_id": task,
                "action": "add", "expected_revision": idx + 2, "expected_task_revision": 1
            }),
        )
        .await;
    }

    let (pass_mf, pass_rr) = submit_single_case(env, &env.worker_a, TASK_PASS, "pass.log").await;
    let (m1, rr1, sha_a) = submit_two_case_partial(env).await;
    assert_contributor_review_refused(env, TASK_PASS, &pass_rr, &pass_mf).await;

    record_review(env, TASK_PASS, (&pass_rr, &pass_mf), "pass", None).await;
    record_review(env, TASK_PARTIAL, (&rr1, &m1), "reject", None).await;
    assert_done_sibling_not_reopened(env, &pass_mf).await;

    rework_partial_with_carried_case(env, &m1, &sha_a).await;
    verify_impl_return_scope_free_reclaim(env).await;
}

async fn assert_contributor_review_refused(
    env: &RecoveryEnv,
    task_id: &str,
    rr_id: &str,
    mf_id: &str,
) {
    let rev = env.task_revision(&env.worker_a, task_id).await;
    let err = env
        .err(
            &env.worker_a,
            "work_claim",
            json!({
                "project_id": PROJECT, "task_id": task_id, "phase": "review",
                "expected_revision": rev, "review_request_id": rr_id,
                "target_manifest_id": mf_id, "gate": "review"
            }),
        )
        .await;
    assert_eq!(err["error"]["code"], "REVIEW_INDEPENDENCE");
}

async fn assert_done_sibling_not_reopened(env: &RecoveryEnv, pass_mf: &str) {
    let pass_task = env
        .ok(
            &env.coordinator,
            "task_get",
            json!({"project_id": PROJECT, "task_id": TASK_PASS}),
        )
        .await;
    assert_eq!(pass_task["status_category"], "done");
    let re_rev = env
        .err(
            &env.coordinator,
            "review_request",
            json!({
                "project_id": PROJECT, "task_id": TASK_PASS,
                "expected_revision": pass_task["revision"],
                "target_manifest_id": pass_mf, "gate": "review"
            }),
        )
        .await;
    assert_eq!(re_rev["error"]["code"], "REVIEW_TARGET_MISMATCH");
}

async fn submit_single_case(
    env: &RecoveryEnv,
    creds: &Credentials,
    task_id: &str,
    name: &str,
) -> (String, String) {
    let (_, _, cl) = env.claim_impl(creds, task_id).await;
    let (aid, sha) = env.upload_attachment(creds, task_id, name, b"PASS\n").await;
    let manifest = json!({
        "kind": "artifact",
        "artifact_refs": [{"artifact_id": aid, "sha256": sha}],
        "checks": [{"name": "unit", "result": "passed"}]
    });
    let acc = json!([{"item": 0, "evidence_refs": [{"kind": "attachment", "attachment_id": aid, "sha256": sha}]}]);
    submit_manifest(env, creds, task_id, &cl, (manifest, acc)).await
}

async fn submit_two_case_partial(env: &RecoveryEnv) -> (String, String, String) {
    let (_, _, cl) = env.claim_impl(&env.worker_b, TASK_PARTIAL).await;
    let (a_id, sha_a) = env
        .upload_attachment(&env.worker_b, TASK_PARTIAL, "case_a.log", b"case_a PASS\n")
        .await;
    let (b_id, sha_b) = env
        .upload_attachment(&env.worker_b, TASK_PARTIAL, "case_b_v1.log", b"case_b v1\n")
        .await;
    let manifest = json!({
        "kind": "artifact",
        "artifact_refs": [{"artifact_id": a_id, "sha256": sha_a}, {"artifact_id": b_id, "sha256": sha_b}],
        "checks": [{"name": "case_a", "result": "passed"}, {"name": "case_b", "result": "passed"}]
    });
    let acc = json!([
        {"item": 0, "evidence_refs": [{"kind": "attachment", "attachment_id": a_id, "sha256": sha_a}]},
        {"item": 1, "evidence_refs": [{"kind": "attachment", "attachment_id": b_id, "sha256": sha_b}]}
    ]);
    let (m1, rr1) = submit_manifest(env, &env.worker_b, TASK_PARTIAL, &cl, (manifest, acc)).await;
    (m1, rr1, sha_a)
}

async fn rework_partial_with_carried_case(env: &RecoveryEnv, m1: &str, sha_a: &str) {
    let (_, _, cl) = env.claim_impl(&env.worker_b, TASK_PARTIAL).await;
    let (b2_id, sha_b2) = env
        .upload_attachment(
            &env.worker_b,
            TASK_PARTIAL,
            "case_b_v2.log",
            b"case_b v2 PASS\n",
        )
        .await;
    let manifest = json!({
        "kind": "artifact",
        "artifact_refs": [{"artifact_id": b2_id, "sha256": sha_b2}],
        "checks": [{"name": "case_b", "result": "passed"}]
    });
    let acc = json!([
        {"item": 0, "evidence_refs": [{
            "kind": "carried", "producer": env.worker_b.issuer_id,
            "target": m1, "sha256": sha_a, "check_name": "case_a"
        }]},
        {"item": 1, "evidence_refs": [{"kind": "attachment", "attachment_id": b2_id, "sha256": sha_b2}]}
    ]);
    let (m2, rr2) = submit_manifest(env, &env.worker_b, TASK_PARTIAL, &cl, (manifest, acc)).await;
    record_review(env, TASK_PARTIAL, (&rr2, &m2), "pass", Some((m1, sha_a))).await;
    let done = env
        .ok(
            &env.coordinator,
            "task_get",
            json!({"project_id": PROJECT, "task_id": TASK_PARTIAL}),
        )
        .await;
    assert_eq!(done["status_category"], "done");
}

async fn submit_manifest(
    env: &RecoveryEnv,
    creds: &Credentials,
    task_id: &str,
    claim: &Value,
    (manifest, acc): (Value, Value),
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
                "project_id": PROJECT, "attempt_id": claim["id"], "claim_token": claim["claim_token"],
                "expected_revision": ctx["task"]["revision"],
                "acceptance_revision": ctx["source_revisions"]["acceptance_revision"],
                "direction_cursor": ctx["direction_cursor"],
                "evidence_manifest": manifest, "acceptance_evidence": acc
            }),
        )
        .await["data"]
        .clone();
    (
        sub["manifest_id"].as_str().unwrap().to_owned(),
        sub["review_request_ids"][0].as_str().unwrap().to_owned(),
    )
}

async fn claim_review_attempt(
    env: &RecoveryEnv,
    task_id: &str,
    (rr_id, manifest_id): (&str, &str),
) -> (String, String) {
    let rev = env.task_revision(&env.reviewer, task_id).await;
    let cl = env
        .ok(
            &env.reviewer,
            "work_claim",
            json!({
                "project_id": PROJECT, "task_id": task_id, "phase": "review",
                "expected_revision": rev, "review_request_id": rr_id,
                "target_manifest_id": manifest_id, "gate": "review"
            }),
        )
        .await["data"]
        .clone();
    (
        cl["id"].as_str().unwrap().to_owned(),
        cl["claim_token"].as_str().unwrap().to_owned(),
    )
}

async fn record_review(
    env: &RecoveryEnv,
    task_id: &str,
    target: (&str, &str),
    verdict: &str,
    carried: Option<(&str, &str)>,
) {
    let (att, tok) = claim_review_attempt(env, task_id, target).await;
    let rep = env
        .ok(
            &env.reviewer,
            "review_evidence_add",
            json!({
                "project_id": PROJECT, "attempt_id": att, "claim_token": tok,
                "title": "Review", "body": "Checked."
            }),
        )
        .await["data"]
        .clone();
    let tmpl = env
        .ok(
            &env.reviewer,
            "review_prepare_assessment",
            json!({"project_id": PROJECT, "task_id": task_id}),
        )
        .await;
    assert_no_secret_exposure(&tmpl, &[&tok]);
    if let Some((m1, sha_a)) = carried {
        assert_eq!(tmpl["prior_target_status"]["prior_verdict_manifest_id"], m1);
        assert!(
            tmpl["prior_target_status"]["carried_check_candidates"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["sha256"] == sha_a && c["check_name"] == "case_a")
        );
    }
    let draft = build_review_draft(
        env,
        (&tmpl, &tok, &rep),
        verdict,
        (task_id, target.0, target.1),
    )
    .await;
    env.ok(&env.reviewer, "review_record", draft).await;
}

async fn build_review_draft(
    env: &RecoveryEnv,
    (tmpl, tok, rep): (&Value, &str, &Value),
    verdict: &str,
    target: (&str, &str, &str),
) -> Value {
    let ev = json!([{"artifact_id": rep["id"], "sha256": rep["sha256"]}]);
    let mut draft = tmpl["draft_review"].clone();
    draft["claim_token"] = json!(tok);
    draft["verdict"] = json!(verdict);
    draft["final_report"] = json!("Independent verdict.");
    draft["inspected_images"] = json!([]);
    let assess = draft["review_assessment"].as_object_mut().unwrap();
    assess.insert("evidence_refs".into(), ev.clone());
    assess.insert(
        "all_applicable_project_requirements_assessed".into(),
        json!(true),
    );
    assess.insert("additional_requirements".into(), json!([]));
    fill_acceptance_rows(&mut draft, verdict, &ev);
    attach_findings_or_resolutions(env, &mut draft, verdict, &ev, target).await;
    draft
}

fn fill_acceptance_rows(draft: &mut Value, verdict: &str, ev: &Value) {
    for row in draft["review_assessment"]["project_requirements"]
        .as_array_mut()
        .unwrap()
    {
        row["result"] = json!("pass");
        row["rationale"] = json!("Project requirements verified.");
        row["evidence_refs"] = ev.clone();
    }
    let rows = draft["review_assessment"]["acceptance"]
        .as_array_mut()
        .unwrap();
    for (idx, row) in rows.iter_mut().enumerate() {
        let (res, rat) = if verdict == "reject" && idx == 1 {
            ("fail", "Failed boundary.")
        } else {
            ("pass", "Verified.")
        };
        row["result"] = json!(res);
        row["rationale"] = json!(rat);
        row["evidence_refs"] = ev.clone();
    }
}

async fn attach_findings_or_resolutions(
    env: &RecoveryEnv,
    draft: &mut Value,
    verdict: &str,
    ev: &Value,
    (task_id, rr_id, manifest_id): (&str, &str, &str),
) {
    if verdict == "reject" {
        draft["reason"] = json!("case_b failed; case_a passed");
        draft["checks"] = json!([
            {"name": "case_a", "result": "passed", "evidence_refs": ev},
            {"name": "case_b", "result": "failed", "evidence_refs": ev}
        ]);
        draft["findings"] = json!([{
            "client_ref": "f-case-b", "severity": "blocking",
            "description": "case_b boundary defect", "evidence_refs": ev
        }]);
        return;
    }
    draft["findings"] = json!([]);
    let rctx = env
        .ok(
            &env.reviewer,
            "review_context",
            json!({
                "project_id": PROJECT, "task_id": task_id,
                "review_request_id": rr_id, "target_manifest_id": manifest_id, "gate": "review"
            }),
        )
        .await;
    if let Some(open) = rctx["findings"]
        .as_array()
        .and_then(|a| a.iter().find(|f| f["state"] == "open"))
    {
        draft["finding_resolutions"] = json!([{
            "finding_id": open["id"], "disposition": "resolved",
            "evidence_refs": ev, "reason": "Verified case_b fix while carrying case_a."
        }]);
    }
}

async fn verify_impl_return_scope_free_reclaim(env: &RecoveryEnv) {
    let (mf, rr) = submit_single_case(env, &env.worker_a, TASK_RETURN, "impl_v1.log").await;
    let (att, tok) = claim_review_attempt(env, TASK_RETURN, (&rr, &mf)).await;
    let cur = env
        .ok(
            &env.reviewer,
            "task_context",
            json!({"project_id": PROJECT, "task_id": TASK_RETURN}),
        )
        .await["direction_cursor"]
        .clone();
    env.ok(
        &env.reviewer,
        "review_record",
        json!({
            "project_id": PROJECT, "attempt_id": att, "claim_token": tok,
            "review_request_id": rr, "target_manifest_id": mf, "gate": "review",
            "direction_cursor": cur, "verdict": "evidence_missing",
            "reason": "Missing trace log for acceptance 0."
        }),
    )
    .await;
    let resumed = env
        .ok(
            &env.worker_a,
            "work_resume",
            json!({"project_id": PROJECT, "task_id": TASK_RETURN}),
        )
        .await;
    assert_eq!(resumed["resume_state"], "returned_claim", "{resumed}");
    let cur_rev = resumed["target"]["revision"].as_i64().unwrap();
    let rotated = env
        .ok(
            &env.worker_a,
            "work_claim",
            json!({"project_id": PROJECT, "task_id": TASK_RETURN, "expected_revision": cur_rev}),
        )
        .await["data"]
        .clone();
    assert!(rotated["claim_token"].as_str().is_some());
}
