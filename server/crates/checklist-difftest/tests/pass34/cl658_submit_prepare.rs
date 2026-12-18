//! End-to-end PG 19 + MCP tests for CL-658 (`work_submit_prepare` assembly and round-trip).

use super::harness::*;

pub(crate) async fn run(env: &Pass34Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp) {
    verify_rich_prepare_facts_and_blockers(env, mcp_a, mcp_b).await;
    verify_clean_round_trip_and_stale_mutation(env, mcp_a).await;
}

async fn verify_rich_prepare_facts_and_blockers(env: &Pass34Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp) {
    let tid = "p34-cl658-rich";
    env.seed_ticket(tid, "P34-658", "Rich submit prepare ticket", json!([
        {"text": "Unit test passes", "required_proof": ["test"]},
        {"text": "Installed app check", "required_proof": ["installed"]}
    ])).await;

    seed_prior_rejected_review(env, mcp_a, mcp_b, tid).await;

    let (att, tok, _) = env.claim_ticket(mcp_a, tid).await;
    let cap_sha = env.seed_verified_capture(tid, &att, "cap-658-fresh").await;
    seed_stale_capture_and_blockers(env, mcp_a, tid, (&att, &tok)).await;

    let prep = env.ok(mcp_a, "work_submit_prepare", json!({"project_id": PROJECT, "task_id": tid})).await;
    assert_rich_prepare_assertions(&prep, &cap_sha, &att);
}

async fn seed_prior_rejected_review(env: &Pass34Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp, tid: &str) {
    // Seed prior manifest + rejected review with a passing check so carried_passes populates.
    let (a0, t0, _) = env.claim_ticket(mcp_a, tid).await;
    let (p_art, p_sha, _) = env.upload_attachment(&env.worker_a, mcp_a, tid, ("prior.txt", b"prior", None)).await;
    let mut mcp_c = env.mcp(&env.checker_c);
    let (r0, r0_sha, _) = env.upload_attachment(
        &env.checker_c, &mut mcp_c, tid, ("run0.md", b"run0", Some("Independent build build-658-v0")),
    ).await;
    let ctx0 = env.ok(mcp_a, "task_context", json!({"project_id": PROJECT, "task_id": tid})).await;
    let sub0 = env.ok(mcp_a, "work_submit", json!({
        "project_id": PROJECT, "attempt_id": a0, "claim_token": t0,
        "expected_revision": ctx0["task"]["revision"], "acceptance_revision": ctx0["task"]["acceptance_revision"],
        "direction_cursor": ctx0["direction_cursor"],
        "evidence_manifest": {
            "kind": "artifact", "installed_build_id": "build-658-v0",
            "artifact_refs": [{"artifact_id": p_art, "sha256": p_sha}],
            "checks": [{"name": "prior_unit", "result": "passed"}]
        },
        "acceptance_evidence": [
            {"item": 0, "evidence_refs": [{"kind": "check", "name": "prior_unit"}]},
            {"item": 1, "observation": "installed", "evidence_refs": [{"kind": "check_runner_report", "attachment_id": r0, "sha256": r0_sha, "build_id": "build-658-v0"}]}
        ]
    })).await["data"].clone();
    let (m0, rr0) = (sub0["manifest_id"].as_str().unwrap(), sub0["review_request_ids"][0].as_str().unwrap());
    let (rc0, rt0) = env.claim_review(mcp_b, tid, rr0, m0).await;
    let bctx = env.ok(mcp_b, "task_context", json!({"project_id": PROJECT, "task_id": tid})).await;
    env.ok(mcp_b, "review_record", json!({
        "project_id": PROJECT, "attempt_id": rc0, "claim_token": rt0,
        "review_request_id": rr0, "target_manifest_id": m0, "gate": "review",
        "verdict": "reject", "reason": "Rework for fresh capture",
        "direction_cursor": bctx["direction_cursor"],
        "checks": [{"name": "prior_review_smoke", "result": "passed"}]
    })).await;
}

async fn seed_stale_capture_and_blockers(
    env: &Pass34Env, mcp_a: &mut Mcp, tid: &str, (att, tok): (&str, &str),
) {
    // Stale capture (failed) + unavailable attachment.
    sqlx::query(
        "INSERT INTO checklist.workflow_records
         (project_id,id,revision,family,task_id,parent_id,state,details,created_at)
         VALUES($1,'cap-658-stale',1,'source_capture',$2,$3,'failed','{\"format\":\"imported-descriptor/1\"}'::jsonb,clock_timestamp())",
    ).bind(PROJECT).bind(tid).bind(att).execute(&env.fixture.pool).await.unwrap();
    let (unavail_id, _, _) = env.upload_attachment(&env.worker_a, mcp_a, tid, ("stale.txt", b"stale", None)).await;
    sqlx::query("UPDATE checklist.attachments SET availability='original_cleaned' WHERE project_id=$1 AND id=$2")
        .bind(PROJECT).bind(&unavail_id).execute(&env.fixture.pool).await.unwrap();

    // Checkpoint with newly_run_checks + open_issues limitation.
    env.ok(mcp_a, "work_checkpoint", json!({
        "project_id": PROJECT, "attempt_id": att, "claim_token": tok,
        "progress": "Ran local checks",
        "evidence_refs": [{"kind": "check", "name": "cargo_clippy"}],
        "open_issues": [{"summary": "Pending macOS smoke test", "severity": "non_blocking"}]
    })).await;

    // Blocking human request + unresolved owner direction + active writable descendant.
    env.ok(mcp_a, "human_request_create", json!({
        "project_id": PROJECT, "task_id": tid, "title": "Need approval", "blocking": true,
        "questions": [{"id": "q1", "prompt": "Proceed with submission?"}]
    })).await;
    env.insert_owner_message(tid, "direction", true, "Address owner direction before submit").await;
    seed_writable_descendant(env, tid, att).await;
}

async fn seed_writable_descendant(env: &Pass34Env, tid: &str, parent_att: &str) {
    let child_id = "p34-cl658-child";
    sqlx::query(
        "INSERT INTO checklist.attempts
         (project_id,id,task_id,revision,phase,state,principal,session_id,parent_attempt_id,started_at)
         VALUES($1,$2,$3,1,'implementation','active','child-worker',$4,$5,clock_timestamp())",
    ).bind(PROJECT).bind(child_id).bind(tid).bind(&env.worker_b.issuer_id).bind(parent_att)
        .execute(&env.fixture.pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.reservation_storage (id) VALUES ('fixture-namespace') ON CONFLICT DO NOTHING")
        .execute(&env.fixture.pool).await.unwrap();
    let digest = Digest::hash(b"/src/child.rs");
    sqlx::query(
        "INSERT INTO checklist.reservations
         (project_id,attempt_id,ordinal,scope_kind,permission,storage_id,canonical_path,declared_path,path_digest)
         VALUES($1,$2,1,'file','write','fixture-namespace','/src/child.rs','/src/child.rs',$3)",
    ).bind(PROJECT).bind(child_id).bind(digest.as_bytes().to_vec())
        .execute(&env.fixture.pool).await.unwrap();
}

fn assert_rich_prepare_assertions(prep: &Value, cap_sha: &str, att: &str) {
    assert_prepare_draft_and_summary(prep, cap_sha, att);
    assert_prepare_uncertain_stale_and_blockers(prep);
}

fn assert_prepare_draft_and_summary(prep: &Value, cap_sha: &str, att: &str) {
    assert_eq!((&prep["read_only"], &prep["submission_effect"], &prep["claim_token_omitted"]), (&json!(true), &json!(false), &json!(true)));
    assert_eq!(prep["ready_to_submit"], false);
    assert!(prep["draft_submission"].get("claim_token").is_none());
    assert_eq!(prep["draft_submission"]["attempt_id"], att);
    assert_eq!(prep["draft_submission"]["evidence_manifest"]["kind"], "source");
    assert_eq!(prep["draft_submission"]["evidence_manifest"]["source_capture"]["sha256"], cap_sha);

    let ev_sum = &prep["evidence_summary"];
    let newly = ev_sum["newly_run_checks"].as_array().unwrap();
    assert!(newly.iter().any(|c| c["name"] == "cargo_clippy" && c["inferred_pass"] == false && c["needs_explicit_result"] == true), "{newly:?}");
    let carried = ev_sum["carried_passes"].as_array().unwrap();
    assert!(carried.iter().any(|c| c["check_name"] == "prior_review_smoke" && c["source"] == "prior_review"), "{carried:?}");
    let lims = ev_sum["limitations"].as_array().unwrap();
    assert!(lims.iter().any(|l| l["source"] == "checkpoint_open_issue"), "{lims:?}");
}

fn assert_prepare_uncertain_stale_and_blockers(prep: &Value) {
    let uncertain = prep["uncertain_matches"].as_array().unwrap();
    assert!(uncertain.iter().all(|u| u["selected"] == false), "{uncertain:?}");
    assert!(uncertain.iter().any(|u| u["kind"] == "check" && u["name"] == "cargo_clippy"), "{uncertain:?}");
    assert!(uncertain.iter().any(|u| u["kind"] == "carried"), "{uncertain:?}");

    let stale = prep["stale_evidence"].as_array().unwrap();
    assert!(stale.iter().any(|s| s["kind"] == "source_capture" && s["what_to_recapture"].is_string()), "{stale:?}");
    assert!(stale.iter().any(|s| s["kind"] == "attachment" && s["what_to_recapture"].is_string()), "{stale:?}");

    let blockers = &prep["blockers"];
    assert!(!blockers["blocking_requests"].as_array().unwrap().is_empty());
    assert!(!blockers["unresolved_directions"].as_array().unwrap().is_empty());
    assert!(!blockers["writable_descendants"].as_array().unwrap().is_empty());
}

async fn verify_clean_round_trip_and_stale_mutation(env: &Pass34Env, mcp_a: &mut Mcp) {
    verify_clean_prepare_round_trip(env, mcp_a).await;
    verify_stale_prepared_draft_refused(env, mcp_a).await;
}

async fn verify_clean_prepare_round_trip(env: &Pass34Env, mcp_a: &mut Mcp) {
    // Clean round-trip: prepare -> add claim_token -> work_submit succeeds!
    let (att1, tok1, _) = env.claim_ticket(mcp_a, TASK_1).await;
    env.upload_attachment(&env.worker_a, mcp_a, TASK_1, ("clean.txt", b"clean report", None)).await;
    let prep1 = env.ok(mcp_a, "work_submit_prepare", json!({"project_id": PROJECT, "task_id": TASK_1})).await;
    assert_eq!(prep1["ready_to_submit"], true, "{prep1}");
    let mut draft1 = prep1["draft_submission"].clone();
    assert!(draft1.get("task_id").is_none(), "draft_submission must match work_submit schema without undeclared task_id");
    draft1["claim_token"] = json!(tok1);
    let sub1 = env.ok(mcp_a, "work_submit", draft1).await["data"].clone();
    assert!(sub1["manifest_id"].is_string());
    assert_eq!(prep1["target"]["attempt_id"], att1);
}

async fn verify_stale_prepared_draft_refused(env: &Pass34Env, mcp_a: &mut Mcp) {
    // Mutate ticket revision / acceptance after prepare -> submitting stale prepared draft fails!
    let (att2, tok2, rev2) = env.claim_ticket(mcp_a, TASK_2).await;
    env.upload_attachment(&env.worker_a, mcp_a, TASK_2, ("clean2.txt", b"clean2", None)).await;
    let prep2 = env.ok(mcp_a, "work_submit_prepare", json!({"project_id": PROJECT, "task_id": TASK_2})).await;
    assert_eq!(prep2["target"]["attempt_id"], att2);
    env.ok(mcp_a, "task_edit", json!({
        "project_id": PROJECT, "task_id": TASK_2, "expected_revision": rev2,
        "patch": {"acceptance": ["Mutated acceptance after prepare"]}
    })).await;
    let mut stale_draft = prep2["draft_submission"].clone();
    stale_draft["claim_token"] = json!(tok2);
    let stale_err = env.err(mcp_a, "work_submit", stale_draft).await;
    assert!(matches!(stale_err["error"]["code"].as_str(), Some("REVISION_CONFLICT" | "EVIDENCE_STALE")), "{stale_err}");
}
