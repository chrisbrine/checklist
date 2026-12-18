//! End-to-end PG 19 + MCP tests for CL-439 (structured required_proof types and enforcement).

use super::harness::*;

pub(crate) async fn run(env: &Pass34Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp) {
    verify_create_edit_and_invalidation(env, mcp_a).await;
    verify_required_proof_and_runner_rules(env, mcp_a, mcp_b).await;
    verify_answered_request_and_batch_carried(env, mcp_a).await;
}

async fn verify_create_edit_and_invalidation(env: &Pass34Env, mcp_a: &mut Mcp) {
    let created = env.ok(mcp_a, "task_create", json!({
        "project_id": PROJECT, "epic_id": EPIC_A, "title": "CL-439 mixed acceptance",
        "brief": "Check backward compatibility and canonical required_proof ordering",
        "readiness": "ready",
        "acceptance": [
            "Plain string stays string",
            {"text": "Normalized proof list", "required_proof": ["owner", "native", "test", "native"]}
        ]
    })).await["data"].clone();
    assert_eq!(created["acceptance"][0], "Plain string stays string");
    assert_eq!(created["acceptance"][1]["required_proof"], json!(["test", "native", "owner"]));

    let bad = env.err(mcp_a, "task_create", json!({
        "project_id": PROJECT, "epic_id": EPIC_A, "title": "Invalid proof kind",
        "brief": "Should fail validation", "readiness": "ready",
        "acceptance": [{"text": "Bad item", "required_proof": ["manual"]}]
    })).await;
    assert_eq!(bad["error"]["code"], "INVALID_INPUT");

    let (att1, tok1, _) = env.claim_ticket(mcp_a, TASK_1).await;
    let (man1, _, _, _) = env.submit_artifact(&env.worker_a, mcp_a, TASK_1, (&att1, &tok1), ("a1.txt", b"ok")).await;
    let before = env.ok(mcp_a, "task_get", json!({"project_id": PROJECT, "task_id": TASK_1})).await;
    assert_eq!(before["current_manifest_id"], man1);
    let edited = env.ok(mcp_a, "task_edit", json!({
        "project_id": PROJECT, "task_id": TASK_1, "expected_revision": before["revision"],
        "patch": {"acceptance": [{"text": "Verify behavior", "required_proof": ["test"]}]}
    })).await["data"].clone();
    assert_eq!(edited["acceptance_revision"], before["acceptance_revision"].as_i64().unwrap() + 1);
    assert!(edited["current_manifest_id"].is_null(), "changing required_proof must invalidate manifest");
}

async fn verify_required_proof_and_runner_rules(env: &Pass34Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp) {
    let tid = "p34-cl439-all";
    env.seed_ticket(tid, "P34-439", "All four required proofs", json!([
        {"text": "Unit test passes", "required_proof": ["test"]},
        {"text": "Installed app verified", "required_proof": ["installed"]},
        {"text": "Native route verified", "required_proof": ["native"]},
        {"text": "Owner sign-off", "required_proof": ["owner"]}
    ])).await;
    let (att_id, tok, _) = env.claim_ticket(mcp_a, tid).await;
    let (art_id, art_sha, _) = env.upload_attachment(&env.worker_a, mcp_a, tid, ("impl.txt", b"impl output", None)).await;
    assert_limitation_only_rejected(env, mcp_a, tid, (&att_id, &tok, &art_id, &art_sha)).await;

    let mut mcp_c = env.mcp(&env.checker_c);
    let build_id = "build-p34-439";
    let (contrib_id, contrib_sha, _) = env.upload_attachment(
        &env.worker_a, mcp_a, tid, ("contrib-check.md", b"self check", Some("Check runner build build-p34-439")),
    ).await;
    let (indep_id, indep_sha, _) = env.upload_attachment(
        &env.checker_c, &mut mcp_c, tid, ("indep-check.md", b"independent check", Some("Independent runner build build-p34-439")),
    ).await;
    assert_runner_provenance_and_build(env, mcp_a, tid, (&att_id, &tok, &art_id, &art_sha), (&contrib_id, &contrib_sha, &indep_id, &indep_sha, build_id)).await;
    assert_owner_proof_and_review_context(env, mcp_a, mcp_b, tid, (&att_id, &tok, &art_id, &art_sha), (&indep_id, &indep_sha, build_id)).await;
}

async fn assert_limitation_only_rejected(
    env: &Pass34Env, mcp_a: &mut Mcp, tid: &str, (att_id, tok, art_id, art_sha): (&str, &str, &str, &str),
) {
    let ctx = env.ok(mcp_a, "task_context", json!({"project_id": PROJECT, "task_id": tid})).await;
    let err = env.err(mcp_a, "work_submit", json!({
        "project_id": PROJECT, "attempt_id": att_id, "claim_token": tok,
        "expected_revision": ctx["task"]["revision"], "acceptance_revision": ctx["task"]["acceptance_revision"],
        "direction_cursor": ctx["direction_cursor"],
        "evidence_manifest": {"kind": "artifact", "artifact_refs": [{"artifact_id": art_id, "sha256": art_sha}], "checks": []},
        "acceptance_evidence": [
            {"item": 0, "limitation": "not run"}, {"item": 1, "limitation": "not run"},
            {"item": 2, "limitation": "not run"}, {"item": 3, "limitation": "not run"}
        ]
    })).await;
    assert_eq!(err["error"]["code"], "ACCEPTANCE_EVIDENCE_MISSING");
    let uncovered = err["error"]["details"]["uncovered_items"].as_array().unwrap();
    assert_eq!(uncovered.len(), 4, "{uncovered:?}");
    for (idx, kind) in ["test", "installed", "native", "owner"].iter().enumerate() {
        assert_eq!(uncovered[idx]["item"], idx + 1);
        assert_eq!(uncovered[idx]["item_index"], idx);
        assert_eq!(uncovered[idx]["missing_proof"], json!([kind]));
    }
}

async fn assert_runner_provenance_and_build(
    env: &Pass34Env, mcp_a: &mut Mcp, tid: &str,
    (att_id, tok, art_id, art_sha): (&str, &str, &str, &str),
    (contrib_id, contrib_sha, indep_id, indep_sha, build_id): (&str, &str, &str, &str, &str),
) {
    let ctx = env.ok(mcp_a, "task_context", json!({"project_id": PROJECT, "task_id": tid})).await;
    let contrib_err = env.err(mcp_a, "work_submit", submit_payload(
        &ctx, (att_id, tok, art_id, art_sha), (contrib_id, contrib_sha, build_id, build_id),
    )).await;
    assert_eq!(contrib_err["error"]["code"], "EVIDENCE_STALE");
    assert_eq!(contrib_err["error"]["details"]["item_index"], 1);
    assert_eq!(contrib_err["error"]["details"]["item"], 2);

    let stale_err = env.err(mcp_a, "work_submit", submit_payload(
        &ctx, (att_id, tok, art_id, art_sha), (indep_id, indep_sha, "build-stale-999", build_id),
    )).await;
    assert_eq!(stale_err["error"]["code"], "EVIDENCE_STALE");
    assert_eq!(stale_err["error"]["details"]["item_index"], 1);
    assert_eq!(stale_err["error"]["details"]["item"], 2);
}

async fn assert_owner_proof_and_review_context(
    env: &Pass34Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp, tid: &str,
    (att_id, tok, art_id, art_sha): (&str, &str, &str, &str),
    (indep_id, indep_sha, build_id): (&str, &str, &str),
) {
    // Project-wide human_ui pinned decision MUST NOT bypass per-ticket required_proof: ["owner"].
    sqlx::query(
        "UPDATE checklist.projects SET details = jsonb_set(details, '{pinned_decisions}',
         '[{\"id\":\"pin-439\",\"origin\":\"human_ui\",\"title\":\"Global pin\",\"body\":\"Global policy pin\",\"task_kinds\":[],\"tag_ids\":[]}]'::jsonb, true)
         WHERE id=$1",
    ).bind(PROJECT).execute(&env.fixture.pool).await.unwrap();
    env.ok(mcp_a, "message_send", json!({
        "project_id": PROJECT, "task_id": tid, "kind": "note",
        "body": "Agent note cannot satisfy owner required_proof"
    })).await;
    let ctx = env.ok(mcp_a, "task_context", json!({"project_id": PROJECT, "task_id": tid})).await;
    let no_owner = env.err(mcp_a, "work_submit", submit_payload(
        &ctx, (att_id, tok, art_id, art_sha), (indep_id, indep_sha, build_id, build_id),
    )).await;
    assert_eq!(no_owner["error"]["code"], "ACCEPTANCE_EVIDENCE_MISSING");
    assert_eq!(no_owner["error"]["details"]["uncovered_items"][0]["item_index"], 3);
    assert_eq!(no_owner["error"]["details"]["uncovered_items"][0]["missing_proof"], json!(["owner"]));

    env.insert_owner_message(tid, "note", false, "Owner verified sign-off for CL-439").await;
    let ctx2 = env.ok(mcp_a, "task_context", json!({"project_id": PROJECT, "task_id": tid})).await;
    let sub = env.ok(mcp_a, "work_submit", submit_payload(
        &ctx2, (att_id, tok, art_id, art_sha), (indep_id, indep_sha, build_id, build_id),
    )).await["data"].clone();

    let (man_id, rr_id) = (sub["manifest_id"].as_str().unwrap(), sub["review_request_ids"][0].as_str().unwrap());
    assert_review_contract_required_proofs(env, mcp_b, (tid, rr_id, man_id)).await;
}

async fn assert_review_contract_required_proofs(
    env: &Pass34Env, mcp_b: &mut Mcp, (tid, rr_id, man_id): (&str, &str, &str),
) {
    let rctx = env.ok(mcp_b, "review_context", json!({
        "project_id": PROJECT, "task_id": tid, "review_request_id": rr_id,
        "target_manifest_id": man_id, "gate": "review"
    })).await;
    let contract_acc = rctx["review_contract"]["acceptance"].as_array().unwrap();
    assert_eq!(contract_acc[0]["required_proof"], json!(["test"]));
    assert_eq!(contract_acc[1]["required_proof"], json!(["installed"]));
    assert_eq!(contract_acc[2]["required_proof"], json!(["native"]));
    assert_eq!(contract_acc[3]["required_proof"], json!(["owner"]));
}

fn submit_payload(
    ctx: &Value,
    (att_id, tok, art_id, art_sha): (&str, &str, &str, &str),
    (runner_id, runner_sha, manifest_build, ref_build): (&str, &str, &str, &str),
) -> Value {
    let runner_ref = json!({
        "kind": "check_runner_report", "attachment_id": runner_id,
        "sha256": runner_sha, "build_id": ref_build
    });
    json!({
        "project_id": PROJECT, "attempt_id": att_id, "claim_token": tok,
        "expected_revision": ctx["task"]["revision"], "acceptance_revision": ctx["task"]["acceptance_revision"],
        "direction_cursor": ctx["direction_cursor"],
        "evidence_manifest": {
            "kind": "artifact", "installed_build_id": manifest_build,
            "artifact_refs": [{"artifact_id": art_id, "sha256": art_sha}],
            "checks": [{"name": "unit_tests", "result": "passed"}]
        },
        "acceptance_evidence": [
            {"item": 0, "evidence_refs": [{"kind": "check", "name": "unit_tests"}]},
            {"item": 1, "observation": "installed", "evidence_refs": [runner_ref]},
            {"item": 2, "observation": "native", "evidence_refs": [runner_ref]},
            {"item": 3, "observation": "owner", "evidence_refs": []}
        ]
    })
}

async fn verify_answered_request_and_batch_carried(env: &Pass34Env, mcp_a: &mut Mcp) {
    let req_tid = "p34-cl439-hreq";
    env.seed_ticket(req_tid, "P34-440", "Owner human request proof", json!([
        {"text": "Owner answered question", "required_proof": ["owner"]}
    ])).await;
    let (att, tok, _) = env.claim_ticket(mcp_a, req_tid).await;
    let (art, sha, _) = env.upload_attachment(&env.worker_a, mcp_a, req_tid, ("note.txt", b"req proof", None)).await;
    let hreq = env.ok(mcp_a, "human_request_create", json!({
        "project_id": PROJECT, "task_id": req_tid, "title": "Confirm release?", "blocking": false,
        "questions": [{"id": "q1", "prompt": "Approve owner sign-off?"}]
    })).await["data"].clone();
    env.answer_human_request(hreq["id"].as_str().unwrap(), json!({"q1": "Approved"})).await;
    let ctx = env.ok(mcp_a, "task_context", json!({"project_id": PROJECT, "task_id": req_tid})).await;
    env.ok(mcp_a, "work_submit", json!({
        "project_id": PROJECT, "attempt_id": att, "claim_token": tok,
        "expected_revision": ctx["task"]["revision"], "acceptance_revision": ctx["task"]["acceptance_revision"],
        "direction_cursor": ctx["direction_cursor"],
        "evidence_manifest": {"kind": "artifact", "artifact_refs": [{"artifact_id": art, "sha256": sha}], "checks": []},
        "acceptance_evidence": [{"item": 0, "observation": "owner", "evidence_refs": []}]
    })).await;

    verify_batch_required_proof_and_carried(env, mcp_a).await;
}

async fn seed_and_claim_proof_batch(
    env: &Pass34Env, mcp_a: &mut Mcp, b1: &str, b2: &str,
) -> (Value, Value) {
    env.seed_ticket(b1, "P34-441", "Batch proof 1", json!([{"text": "Test+installed", "required_proof": ["test", "installed"]}])).await;
    env.seed_ticket(b2, "P34-442", "Batch proof 2", json!([{"text": "Native carried", "required_proof": ["native"]}])).await;
    env.add_to_triage(mcp_a, TRIAGE_A, b1).await;
    env.add_to_triage(mcp_a, TRIAGE_A, b2).await;
    let tr = env.ok(mcp_a, "triage_list", json!({"project_id": PROJECT, "triage_id": TRIAGE_A})).await["groups"][0].clone();
    let t1 = env.ok(mcp_a, "task_get", json!({"project_id": PROJECT, "task_id": b1})).await;
    let t2 = env.ok(mcp_a, "task_get", json!({"project_id": PROJECT, "task_id": b2})).await;
    let batch = env.ok(mcp_a, "batch_prepare", json!({
        "project_id": PROJECT, "triage_id": TRIAGE_A, "expected_revision": tr["revision"], "phase": "implementation",
        "tasks": [{"task_id": b1, "expected_revision": t1["revision"]}, {"task_id": b2, "expected_revision": t2["revision"]}]
    })).await["data"].clone();
    let claimed = env.ok(mcp_a, "batch_claim", json!({
        "project_id": PROJECT, "batch_id": batch["id"], "expected_revision": batch["revision"],
        "policy_revision": batch["policy_revision"]
    })).await["data"].clone();
    (batch, claimed)
}

async fn prep_proof_batch_member(
    env: &Pass34Env, mcp_a: &mut Mcp, task_id: &str, (name, body): (&str, &[u8]),
) -> (String, String, Value) {
    let (att, sha, _) = env.upload_attachment(&env.worker_a, mcp_a, task_id, (name, body, None)).await;
    let ctx = env.ok(mcp_a, "task_context", json!({"project_id": PROJECT, "task_id": task_id})).await;
    (att, sha, ctx)
}

async fn verify_batch_required_proof_and_carried(env: &Pass34Env, mcp_a: &mut Mcp) {
    let (b1, b2) = ("p34-cl439-b1", "p34-cl439-b2");
    let (batch, claimed) = seed_and_claim_proof_batch(env, mcp_a, b1, b2).await;
    let claims = claimed["claims"].as_array().unwrap();
    let c1 = claims.iter().find(|c| c["task_id"] == b1).unwrap();
    let c2 = claims.iter().find(|c| c["task_id"] == b2).unwrap();
    let (a1, s1, x1) = prep_proof_batch_member(env, mcp_a, b1, ("b1.txt", b"b1")).await;
    let (a2, s2, x2) = prep_proof_batch_member(env, mcp_a, b2, ("b2.txt", b"b2")).await;
    let bget = env.ok(mcp_a, "batch_get", json!({"project_id": PROJECT, "batch_id": batch["id"]})).await;

    let carried = json!({"kind": "carried", "producer": "ci-runner", "target": "prior-manifest-1", "sha256": "a".repeat(64)});
    let bad_batch = env.err(mcp_a, "batch_submit", json!({
        "project_id": PROJECT, "batch_id": batch["id"], "expected_revision": bget["revision"],
        "members": [
            batch_member(c1, &x1, (&a1, &s1), json!([{"item": 0, "limitation": "skipped"}])),
            batch_member(c2, &x2, (&a2, &s2), json!([{"item": 0, "evidence_refs": [carried]}]))
        ]
    })).await;
    assert_eq!(bad_batch["error"]["code"], "ACCEPTANCE_EVIDENCE_MISSING");

    let ok_batch = env.ok(mcp_a, "batch_submit", json!({
        "project_id": PROJECT, "batch_id": batch["id"], "expected_revision": bget["revision"],
        "members": [
            batch_member(c1, &x1, (&a1, &s1), json!([{"item": 0, "evidence_refs": [carried]}])),
            batch_member(c2, &x2, (&a2, &s2), json!([{"item": 0, "evidence_refs": [carried]}]))
        ]
    })).await;
    assert_eq!(ok_batch["data"]["results"].as_array().unwrap().len(), 2);
}

fn batch_member(claim: &Value, ctx: &Value, (art, sha): (&str, &str), acc_ev: Value) -> Value {
    json!({
        "attempt_id": claim["id"], "claim_token": claim["claim_token"],
        "expected_revision": ctx["task"]["revision"], "acceptance_revision": ctx["task"]["acceptance_revision"],
        "direction_cursor": ctx["direction_cursor"],
        "evidence_manifest": {"kind": "artifact", "artifact_refs": [{"artifact_id": art, "sha256": sha}], "checks": []},
        "acceptance_evidence": acc_ev
    })
}
