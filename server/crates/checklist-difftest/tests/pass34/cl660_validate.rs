//! End-to-end PG 19 + MCP tests for CL-660 (`work_validate` preflight and zero-mutation guarantee).

use super::harness::*;

pub(crate) async fn run(env: &Pass34Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp) {
    let (man_id, rr_id) = verify_single_submit_preflight(env, mcp_a).await;
    verify_single_review_preflight_and_draft_distinction(env, mcp_a, mcp_b, (&man_id, &rr_id)).await;
    verify_batch_submit_and_review_preflight(env, mcp_a, mcp_b).await;
}

async fn db_counts(env: &Pass34Env) -> [i64; 8] {
    let row: (i64, i64, i64, i64, i64, i64, i64, i64) = sqlx::query_as(
        "SELECT
            (SELECT count(*) FROM checklist.attempts),
            (SELECT count(*) FROM checklist.manifests),
            (SELECT count(*) FROM checklist.reviews),
            (SELECT count(*) FROM checklist.findings),
            (SELECT count(*) FROM checklist.deliveries),
            (SELECT count(*) FROM checklist.messages),
            (SELECT count(*) FROM checklist.events),
            (SELECT count(*) FROM checklist.tickets)",
    )
    .fetch_one(&env.fixture.pool).await.unwrap();
    [row.0, row.1, row.2, row.3, row.4, row.5, row.6, row.7]
}

struct SingleSubmitFixture {
    att: String,
    tok: String,
    rev: i64,
    ctx: Value,
    payload: Value,
}

async fn setup_single_submit_fixture(env: &Pass34Env, mcp_a: &mut Mcp) -> SingleSubmitFixture {
    let (att, tok, rev) = env.claim_ticket(mcp_a, TASK_1).await;
    let (art, sha, _) = env.upload_attachment(&env.worker_a, mcp_a, TASK_1, ("v.txt", b"valid", None)).await;
    let ctx = env.ok(mcp_a, "task_context", json!({"project_id": PROJECT, "task_id": TASK_1})).await;
    let payload = json!({
        "attempt_id": att, "claim_token": tok,
        "expected_revision": ctx["task"]["revision"], "acceptance_revision": ctx["task"]["acceptance_revision"],
        "direction_cursor": ctx["direction_cursor"],
        "evidence_manifest": {"kind": "artifact", "artifact_refs": [{"artifact_id": art, "sha256": sha}], "checks": [{"name": "ok", "result": "passed"}]},
        "acceptance_evidence": [{"item": 0, "evidence_refs": [{"kind": "attachment", "attachment_id": art, "sha256": sha}]}]
    });
    SingleSubmitFixture { att, tok, rev, ctx, payload }
}

async fn verify_single_submit_preflight(env: &Pass34Env, mcp_a: &mut Mcp) -> (String, String) {
    let fix = setup_single_submit_fixture(env, mcp_a).await;

    let before = db_counts(env).await;
    let ok_val = env.ok(mcp_a, "work_validate", json!({
        "project_id": PROJECT, "operation": "work_submit", "payload": fix.payload
    })).await;
    assert_eq!((&ok_val["valid"], &ok_val["status"], &ok_val["read_only"], &ok_val["mutates_state"]),
        (&json!(true), &json!("valid"), &json!(true), &json!(false)));
    assert_eq!(db_counts(env).await, before, "work_validate must mutate zero DB rows");

    assert_single_submit_multi_errors(env, mcp_a, &fix, before).await;
    assert_single_submit_missing_token(env, mcp_a, &fix.payload, before).await;

    let mut real_args = fix.payload;
    real_args["project_id"] = json!(PROJECT);
    let sub = env.ok(mcp_a, "work_submit", real_args).await["data"].clone();
    (sub["manifest_id"].as_str().unwrap().to_owned(), sub["review_request_ids"][0].as_str().unwrap().to_owned())
}

async fn assert_single_submit_multi_errors(
    env: &Pass34Env, mcp_a: &mut Mcp, fix: &SingleSubmitFixture, before: [i64; 8],
) {
    let multi_bad = json!({
        "task_id": TASK_1, "attempt_id": fix.att, "claim_token": fix.tok,
        "expected_revision": fix.rev + 50, "acceptance_revision": 99,
        "direction_cursor": fix.ctx["direction_cursor"],
        "evidence_manifest": {"kind": "artifact", "artifact_refs": [], "checks": []},
        "acceptance_evidence": []
    });
    let bad_val = env.ok(mcp_a, "work_validate", json!({
        "project_id": PROJECT, "operation": "work_submit", "payload": multi_bad
    })).await;
    assert_eq!((&bad_val["valid"], &bad_val["status"]), (&json!(false), &json!("invalid")));
    let issues = bad_val["issues"].as_array().unwrap();
    assert!(issues.len() >= 3, "{issues:?}");
    assert!(issues.iter().any(|i| i["code"] == "REVISION_CONFLICT" && i["current_revision"] == fix.rev && i["next_step"]["tool"] == "task_context"), "{issues:?}");
    assert!(issues.iter().any(|i| i["code"] == "ACCEPTANCE_EVIDENCE_MISSING" && i["path"] == "acceptance_evidence[0]" && i["severity"] == "error"), "{issues:?}");
    assert!(!bad_val["missing_evidence"].as_array().unwrap().is_empty());
    assert_eq!(db_counts(env).await, before);
}

async fn assert_single_submit_missing_token(
    env: &Pass34Env, mcp_a: &mut Mcp, valid_payload: &Value, before: [i64; 8],
) {
    let mut no_tok = valid_payload.clone();
    no_tok.as_object_mut().unwrap().remove("claim_token");
    let unavail = env.ok(mcp_a, "work_validate", json!({
        "project_id": PROJECT, "operation": "work_submit", "payload": no_tok
    })).await;
    assert_eq!((&unavail["valid"], &unavail["status"]), (&json!(false), &json!("incomplete_checks")));
    assert!(unavail["unavailable_checks"].as_array().unwrap().iter().any(|u| u["check"] == "claim_token"), "{unavail}");
    assert_eq!(db_counts(env).await, before);
}

async fn verify_single_review_preflight_and_draft_distinction(
    env: &Pass34Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp, (man_id, rr_id): (&str, &str),
) {
    let (r_claim, r_tok) = env.claim_review(mcp_b, TASK_1, rr_id, man_id).await;
    let rev_ev = env.ok(mcp_b, "review_evidence_add", json!({
        "project_id": PROJECT, "attempt_id": r_claim, "claim_token": r_tok,
        "title": "Validate review report", "body": "Checked all items."
    })).await["data"].clone();
    let valid_rev = build_review_payload(env, mcp_b, (TASK_1, rr_id, man_id), (&r_claim, &r_tok), &rev_ev).await;

    let before = db_counts(env).await;
    let ok_val = env.ok(mcp_b, "work_validate", json!({
        "project_id": PROJECT, "operation": "review_record", "payload": valid_rev
    })).await;
    assert_eq!((&ok_val["valid"], &ok_val["status"]), (&json!(true), &json!("valid")));
    assert_eq!(db_counts(env).await, before);

    assert_review_contributor_preflight(env, mcp_a, &valid_rev, before).await;
    assert_review_missing_target_preflight(env, mcp_b, &valid_rev, before).await;
    assert_review_draft_and_record(env, mcp_b, valid_rev, before).await;
}

async fn assert_review_contributor_preflight(
    env: &Pass34Env, mcp_a: &mut Mcp, valid_rev: &Value, before: [i64; 8],
) {
    // Contributor caller gets REVIEW_INDEPENDENCE alongside other payload errors.
    let mut bad_contrib = valid_rev.clone();
    bad_contrib["expected_revision"] = json!(999);
    let contrib_val = env.ok(mcp_a, "work_validate", json!({
        "project_id": PROJECT, "operation": "review_record", "payload": bad_contrib
    })).await;
    let c_issues = contrib_val["issues"].as_array().unwrap();
    assert!(c_issues.iter().any(|i| i["code"] == "REVIEW_INDEPENDENCE"), "{c_issues:?}");
    assert!(c_issues.iter().any(|i| i["code"] == "REVISION_CONFLICT"), "{c_issues:?}");
    assert_eq!(db_counts(env).await, before);
    let mut contrib_real = bad_contrib;
    contrib_real["project_id"] = json!(PROJECT);
    assert!(env.err(mcp_a, "review_record", contrib_real).await["error"]["code"].is_string());
}

async fn assert_review_missing_target_preflight(
    env: &Pass34Env, mcp_b: &mut Mcp, valid_rev: &Value, before: [i64; 8],
) {
    // Missing target distinguishes unavailable checks from failed checks.
    let mut stale_target = valid_rev.clone();
    stale_target["review_request_id"] = json!("missing-rr-660");
    let stale_val = env.ok(mcp_b, "work_validate", json!({
        "project_id": PROJECT, "operation": "review_record", "payload": stale_target
    })).await;
    assert!(stale_val["unavailable_checks"].as_array().unwrap().iter().any(|u| u["check"] == "review_assessment"), "{stale_val}");
    assert!(stale_val["checks"].as_array().unwrap().iter().any(|c| c["check"] == "target_and_revisions" && c["status"] == "failed"), "{stale_val}");
    assert_eq!(db_counts(env).await, before);
}

async fn assert_review_draft_and_record(
    env: &Pass34Env, mcp_b: &mut Mcp, valid_rev: Value, before: [i64; 8],
) {
    // Distinct review_draft_save persists draft (bumps events count unlike read-only work_validate).
    let mut draft_args = valid_rev.clone();
    draft_args["project_id"] = json!(PROJECT);
    let saved = env.ok(mcp_b, "review_draft_save", draft_args).await["data"].clone();
    assert_eq!(saved["draft_verdict"], "pass");
    assert!(db_counts(env).await[6] > before[6], "review_draft_save must persist draft event");

    let mut real_rev = valid_rev;
    real_rev["project_id"] = json!(PROJECT);
    let rec = env.ok(mcp_b, "review_record", real_rev).await["data"].clone();
    assert_eq!(rec["verdict"], "pass");
}

async fn setup_impl_batch_claim(env: &Pass34Env, mcp_a: &mut Mcp) -> (Value, Value) {
    let tr0 = env.ok(mcp_a, "triage_list", json!({"project_id": PROJECT, "triage_id": TRIAGE_A})).await["groups"][0].clone();
    env.ok(mcp_a, "triage_orchestrate", json!({
        "project_id": PROJECT, "triage_id": TRIAGE_A, "action": "start", "expected_revision": tr0["revision"]
    })).await;
    for t in [TASK_2, TASK_3] {
        env.add_to_triage(mcp_a, TRIAGE_A, t).await;
    }
    let tr = env.ok(mcp_a, "triage_list", json!({"project_id": PROJECT, "triage_id": TRIAGE_A})).await["groups"][0].clone();
    let t2 = env.ok(mcp_a, "task_get", json!({"project_id": PROJECT, "task_id": TASK_2})).await;
    let t3 = env.ok(mcp_a, "task_get", json!({"project_id": PROJECT, "task_id": TASK_3})).await;
    let b_impl = env.ok(mcp_a, "batch_prepare", json!({
        "project_id": PROJECT, "triage_id": TRIAGE_A, "expected_revision": tr["revision"], "phase": "implementation",
        "tasks": [{"task_id": TASK_2, "expected_revision": t2["revision"]}, {"task_id": TASK_3, "expected_revision": t3["revision"]}]
    })).await["data"].clone();
    let claimed = env.ok(mcp_a, "batch_claim", json!({
        "project_id": PROJECT, "batch_id": b_impl["id"], "expected_revision": b_impl["revision"],
        "policy_revision": b_impl["policy_revision"]
    })).await["data"].clone();
    (b_impl, claimed)
}

async fn verify_batch_submit_and_review_preflight(env: &Pass34Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp) {
    let (b_impl, claimed) = setup_impl_batch_claim(env, mcp_a).await;

    let (m2, m3) = (
        prep_batch_submit_member(env, mcp_a, TASK_2, &claimed["claims"]).await,
        prep_batch_submit_member(env, mcp_a, TASK_3, &claimed["claims"]).await,
    );
    let bget = env.ok(mcp_a, "batch_get", json!({"project_id": PROJECT, "batch_id": b_impl["id"]})).await;
    let sub_payload = json!({"batch_id": b_impl["id"], "expected_revision": bget["revision"], "members": [m2, m3]});

    let before = db_counts(env).await;
    assert_batch_submit_preflight(env, mcp_a, &sub_payload, before).await;

    let mut real_sub = sub_payload;
    real_sub["project_id"] = json!(PROJECT);
    env.ok(mcp_a, "batch_submit", real_sub).await;
    verify_batch_review_preflight(env, mcp_b).await;
}

async fn assert_batch_submit_preflight(
    env: &Pass34Env, mcp_a: &mut Mcp, sub_payload: &Value, before: [i64; 8],
) {
    let mut bad_sub = sub_payload.clone();
    bad_sub["members"][0]["acceptance_evidence"] = json!([]);
    let bad_res = env.ok(mcp_a, "work_validate", json!({
        "project_id": PROJECT, "operation": "batch_submit", "payload": bad_sub
    })).await;
    assert_eq!(bad_res["valid"], false);
    assert!(bad_res["issues"].as_array().unwrap().iter().any(|i| i["path"].as_str().unwrap_or("").starts_with("members[0].")));
    assert_eq!(db_counts(env).await, before);

    let ok_sub = env.ok(mcp_a, "work_validate", json!({
        "project_id": PROJECT, "operation": "batch_submit", "payload": sub_payload
    })).await;
    assert_eq!(ok_sub["valid"], true, "{ok_sub}");
    assert_eq!(db_counts(env).await, before);
}

async fn prep_batch_submit_member(env: &Pass34Env, mcp_a: &mut Mcp, task_id: &str, claims: &Value) -> Value {
    let c = claims.as_array().unwrap().iter().find(|c| c["task_id"] == task_id).unwrap();
    let (art, sha, _) = env.upload_attachment(&env.worker_a, mcp_a, task_id, ("bm.txt", b"batch", None)).await;
    let ctx = env.ok(mcp_a, "task_context", json!({"project_id": PROJECT, "task_id": task_id})).await;
    json!({
        "attempt_id": c["id"], "claim_token": c["claim_token"],
        "expected_revision": ctx["task"]["revision"], "acceptance_revision": ctx["task"]["acceptance_revision"],
        "direction_cursor": ctx["direction_cursor"],
        "evidence_manifest": {"kind": "artifact", "artifact_refs": [{"artifact_id": art, "sha256": sha}], "checks": []},
        "acceptance_evidence": [{"item": 0, "evidence_refs": [{"kind": "attachment", "attachment_id": art, "sha256": sha}]}]
    })
}

async fn verify_batch_review_preflight(env: &Pass34Env, mcp_b: &mut Mcp) {
    let inputs = env.ok(mcp_b, "review_batch_inputs", json!({"project_id": PROJECT, "triage_id": TRIAGE_A})).await;
    assert_eq!(inputs["tasks"].as_array().map(|a| a.len()), Some(2), "review_batch_inputs={inputs}");
    let b_rev = env.ok(mcp_b, "batch_prepare", json!({
        "project_id": PROJECT, "triage_id": TRIAGE_A, "expected_revision": inputs["triage_revision"],
        "phase": "review", "tasks": inputs["tasks"]
    })).await["data"].clone();
    let claimed = env.ok(mcp_b, "batch_claim", json!({
        "project_id": PROJECT, "batch_id": b_rev["id"], "expected_revision": b_rev["revision"],
        "policy_revision": b_rev["policy_revision"]
    })).await["data"].clone();

    let members = build_batch_review_members(env, mcp_b, &b_rev, &claimed).await;
    let bget = env.ok(mcp_b, "batch_get", json!({"project_id": PROJECT, "batch_id": b_rev["id"]})).await;
    let payload = json!({"batch_id": b_rev["id"], "expected_revision": bget["revision"], "members": members});
    assert_and_record_batch_review(env, mcp_b, payload).await;
}

async fn build_batch_review_members(
    env: &Pass34Env, mcp_b: &mut Mcp, b_rev: &Value, claimed: &Value,
) -> Vec<Value> {
    let mut members = Vec::new();
    for m in b_rev["members"].as_array().unwrap() {
        let tid = m["task_id"].as_str().unwrap();
        let c = claimed["claims"].as_array().unwrap().iter().find(|c| c["task_id"] == tid).unwrap();
        let (cid, ctok) = (c["id"].as_str().unwrap(), c["claim_token"].as_str().unwrap());
        let rev_ev = env.ok(mcp_b, "review_evidence_add", json!({
            "project_id": PROJECT, "attempt_id": cid, "claim_token": ctok,
            "title": "Batch review report", "body": "Batch member verified."
        })).await["data"].clone();
        members.push(build_review_payload(
            env, mcp_b, (tid, m["review_request_id"].as_str().unwrap(), m["target_manifest_id"].as_str().unwrap()),
            (cid, ctok), &rev_ev,
        ).await);
    }
    members
}

async fn assert_and_record_batch_review(env: &Pass34Env, mcp_b: &mut Mcp, payload: Value) {
    let before = db_counts(env).await;
    let val = env.ok(mcp_b, "work_validate", json!({
        "project_id": PROJECT, "operation": "batch_review_record", "payload": payload
    })).await;
    assert_eq!(val["valid"], true, "{val}");
    assert_eq!(db_counts(env).await, before);

    let mut real = payload;
    real["project_id"] = json!(PROJECT);
    env.ok(mcp_b, "batch_review_record", real).await;
}

async fn build_review_payload(
    env: &Pass34Env, mcp: &mut Mcp, (task_id, rr_id, man_id): (&str, &str, &str),
    (claim_id, tok): (&str, &str), rev_ev: &Value,
) -> Value {
    let ev = json!([{"artifact_id": rev_ev["id"], "sha256": rev_ev["sha256"]}]);
    let rctx = env.ok(mcp, "review_context", json!({
        "project_id": PROJECT, "task_id": task_id, "review_request_id": rr_id,
        "target_manifest_id": man_id, "gate": "review"
    })).await;
    let c = &rctx["review_contract"];
    json!({
        "attempt_id": claim_id, "claim_token": tok,
        "review_request_id": rr_id, "target_manifest_id": man_id, "gate": "review",
        "verdict": "pass", "final_report": "Preflight verified",
        "direction_cursor": rctx["direction_cursor"],
        "checks": [{"name": "preflight_review", "result": "passed", "evidence_refs": ev}],
        "review_assessment": {
            "target_manifest_id": man_id, "contract_sha256": c["sha256"],
            "acceptance": fill_contract_rows(&c["acceptance"], "pass", &ev),
            "project_requirements": fill_contract_rows(&c["project_requirements"], "pass", &ev),
            "evidence_refs": ev, "instruction_coverage": c["project_instruction_refs"],
            "all_applicable_project_requirements_assessed": true, "additional_requirements": []
        }
    })
}
