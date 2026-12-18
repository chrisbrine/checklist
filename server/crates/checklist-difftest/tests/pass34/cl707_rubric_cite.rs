//! End-to-end PG 19 + MCP tests for CL-707 (rubric check-runner citation and ambiguity).

use super::harness::*;

pub(crate) async fn run(env: &Pass34Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp) {
    enable_reviewer_report_rubric(env).await;
    verify_cl570_text_record_runner_citation(env, mcp_a, mcp_b).await;
    verify_cl570_reviewer_report_runner_citation(env, mcp_a, mcp_b).await;
    verify_genuine_ambiguity_and_review_context(env, mcp_a, mcp_b).await;
}

async fn enable_reviewer_report_rubric(env: &Pass34Env) {
    let req = json!({
        "default": {
            "checks": [{"id": "acceptance", "text": "Assess all acceptance and project requirements."}],
            "reject_bar": "Reject unsupported claims or defects.",
            "required_evidence_types": ["reviewer_report"]
        }
    });
    sqlx::query(
        "UPDATE checklist.projects
         SET details = jsonb_set(details, '{policy,review_requirements}', $2::jsonb, true)
         WHERE id = $1",
    )
    .bind(PROJECT).bind(req).execute(&env.fixture.pool).await.unwrap();
}

async fn verify_cl570_text_record_runner_citation(env: &Pass34Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp) {
    let mut mcp_c = env.mcp(&env.checker_c);
    let build = "build-cl707-text";
    let (att_id, tok, _) = env.claim_ticket(mcp_a, TASK_1).await;
    let cap_sha = env.seed_verified_capture(TASK_1, &att_id, "cap-cl707-a").await;
    let (runner_id, runner_sha, _) = env.upload_attachment(
        &env.checker_c, &mut mcp_c, TASK_1,
        ("runner-a.md", b"Independent check runner output", Some("Check runner build build-cl707-text")),
    ).await;
    sqlx::query("UPDATE checklist.attachments SET details = details || '{\"evidence_class\":\"text_record\"}'::jsonb WHERE project_id=$1 AND id=$2")
        .bind(PROJECT).bind(&runner_id).execute(&env.fixture.pool).await.unwrap();

    let sub = env.submit_manifest(
        mcp_a, TASK_1, (&att_id, &tok),
        json!({
            "kind": "source", "installed_build_id": build,
            "source_capture": {"capture_id": "cap-cl707-a", "sha256": cap_sha},
            "artifact_refs": [], "checks": [{"name": "suite", "result": "passed"}]
        }),
        json!([{
            "item": 0, "observation": "installed",
            "evidence_refs": [{"kind": "check_runner_report", "attachment_id": runner_id, "sha256": runner_sha, "build_id": build}]
        }]),
    ).await;

    let (man_id, rr_id) = (sub["manifest_id"].as_str().unwrap(), sub["review_request_ids"][0].as_str().unwrap());
    let (rev_claim, rev_tok) = env.claim_review(mcp_b, TASK_1, rr_id, man_id).await;
    let rev_ev = env.ok(mcp_b, "review_evidence_add", json!({
        "project_id": PROJECT, "attempt_id": rev_claim, "claim_token": rev_tok,
        "title": "Independent reviewer report A", "body": "Cross-checked runner report."
    })).await["data"].clone();
    let refs = json!([
        {"artifact_id": rev_ev["id"], "sha256": rev_ev["sha256"]},
        {"artifact_id": runner_id, "sha256": runner_sha}
    ]);
    let recorded = submit_pass_with_refs(env, mcp_b, (TASK_1, rr_id, man_id), (&rev_claim, &rev_tok), &refs).await;
    assert_eq!(recorded["verdict"], "pass");
    assert_eq!(recorded["review_assessment"]["review_evidence_requirements"]["ambiguous_reference_count"], 0);
}

async fn seed_checker_reviewer_report(env: &Pass34Env, mcp_a: &mut Mcp, build: &str) -> Value {
    let mut mcp_c = env.mcp(&env.checker_c);
    let (a1, t1, _) = env.claim_ticket(mcp_a, TASK_2).await;
    let (m1, rr1, _, _) = env.submit_artifact(&env.worker_a, mcp_a, TASK_2, (&a1, &t1), ("v1.txt", b"v1")).await;
    let (c_claim, c_tok) = env.claim_review(&mut mcp_c, TASK_2, &rr1, &m1).await;
    let c_rep = env.ok(&mut mcp_c, "review_evidence_add", json!({
        "project_id": PROJECT, "attempt_id": c_claim, "claim_token": c_tok,
        "title": format!("Check runner report build {build}"), "body": "Installed verification details"
    })).await["data"].clone();
    let cctx = env.ok(&mut mcp_c, "task_context", json!({"project_id": PROJECT, "task_id": TASK_2})).await;
    env.ok(&mut mcp_c, "review_record", json!({
        "project_id": PROJECT, "attempt_id": c_claim, "claim_token": c_tok,
        "review_request_id": rr1, "target_manifest_id": m1, "gate": "review",
        "verdict": "reject", "reason": "Return for source manifest submission",
        "direction_cursor": cctx["direction_cursor"], "checks": []
    })).await;
    c_rep
}

async fn submit_source_with_checker_report(
    env: &Pass34Env, mcp_a: &mut Mcp, c_rep: &Value, build: &str,
) -> (String, String) {
    let (a2, t2, _) = env.claim_ticket(mcp_a, TASK_2).await;
    let cap_sha = env.seed_verified_capture(TASK_2, &a2, "cap-cl707-b").await;
    let sub2 = env.submit_manifest(
        mcp_a, TASK_2, (&a2, &t2),
        json!({
            "kind": "source", "installed_build_id": build,
            "source_capture": {"capture_id": "cap-cl707-b", "sha256": cap_sha},
            "artifact_refs": [], "checks": [{"name": "suite", "result": "passed"}]
        }),
        json!([{
            "item": 0, "observation": "installed",
            "evidence_refs": [{"kind": "check_runner_report", "attachment_id": c_rep["id"], "sha256": c_rep["sha256"], "build_id": build}]
        }]),
    ).await;
    (sub2["manifest_id"].as_str().unwrap().to_owned(), sub2["review_request_ids"][0].as_str().unwrap().to_owned())
}

async fn verify_cl570_reviewer_report_runner_citation(env: &Pass34Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp) {
    let build = "build-cl707-rev";
    let c_rep = seed_checker_reviewer_report(env, mcp_a, build).await;
    let (m2, rr2) = submit_source_with_checker_report(env, mcp_a, &c_rep, build).await;

    let (b_claim, b_tok) = env.claim_review(mcp_b, TASK_2, &rr2, &m2).await;
    let (b_note, b_note_sha, _) = env.upload_attachment(&env.worker_b, mcp_b, TASK_2, ("note.txt", b"not a reviewer report", None)).await;
    let only_runner = json!([
        {"artifact_id": b_note, "sha256": b_note_sha},
        {"artifact_id": c_rep["id"], "sha256": c_rep["sha256"]}
    ]);
    let missing = try_pass_with_refs(env, mcp_b, (TASK_2, &rr2, &m2), (&b_claim, &b_tok), &only_runner).await;
    assert_eq!(missing["error"]["code"], "REVIEW_EVIDENCE_MISSING");
    assert_eq!(missing["error"]["details"]["missing_evidence_types"], json!(["reviewer_report"]));

    let b_rep = env.ok(mcp_b, "review_evidence_add", json!({
        "project_id": PROJECT, "attempt_id": b_claim, "claim_token": b_tok,
        "title": "Independent reviewer report B", "body": "Confirmed check runner report."
    })).await["data"].clone();
    let both = json!([
        {"artifact_id": b_rep["id"], "sha256": b_rep["sha256"]},
        {"artifact_id": c_rep["id"], "sha256": c_rep["sha256"]}
    ]);
    let ok = submit_pass_with_refs(env, mcp_b, (TASK_2, &rr2, &m2), (&b_claim, &b_tok), &both).await;
    assert_eq!(ok["verdict"], "pass");
    assert_eq!(ok["review_assessment"]["review_evidence_requirements"]["ambiguous_reference_count"], 0);
}

struct AmbiguousSubmission {
    man_id: String,
    rr_id: String,
    att1: String,
    att2: String,
    sha1: String,
}

async fn seed_ambiguous_alias_submission(env: &Pass34Env, mcp_a: &mut Mcp) -> AmbiguousSubmission {
    let (a, t, _) = env.claim_ticket(mcp_a, TASK_3).await;
    let (att1, sha1, _) = env.upload_attachment(&env.worker_a, mcp_a, TASK_3, ("dup-1.txt", b"identical bytes", None)).await;
    let (att2, _, _) = env.upload_attachment(&env.worker_a, mcp_a, TASK_3, ("dup-2.txt", b"identical bytes", None)).await;
    sqlx::query("UPDATE checklist.attachments SET artifact_id='shared-alias-707' WHERE project_id=$1 AND id IN ($2,$3)")
        .bind(PROJECT).bind(&att1).bind(&att2).execute(&env.fixture.pool).await.unwrap();

    let sub = env.submit_manifest(
        mcp_a, TASK_3, (&a, &t),
        json!({
            "kind": "artifact",
            "artifact_refs": [{"artifact_id": att1, "sha256": sha1}, {"artifact_id": att2, "sha256": sha1}],
            "checks": []
        }),
        json!([{"item": 0, "evidence_refs": [{"kind": "attachment", "attachment_id": att1, "sha256": sha1}]}]),
    ).await;
    AmbiguousSubmission {
        man_id: sub["manifest_id"].as_str().unwrap().to_owned(),
        rr_id: sub["review_request_ids"][0].as_str().unwrap().to_owned(),
        att1,
        att2,
        sha1,
    }
}

async fn verify_genuine_ambiguity_and_review_context(env: &Pass34Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp) {
    let seeded = seed_ambiguous_alias_submission(env, mcp_a).await;
    let (r_claim, r_tok) = env.claim_review(mcp_b, TASK_3, &seeded.rr_id, &seeded.man_id).await;
    let r_rep = env.ok(mcp_b, "review_evidence_add", json!({
        "project_id": PROJECT, "attempt_id": r_claim, "claim_token": r_tok,
        "title": "Ambiguity review", "body": "Checking alias disambiguation"
    })).await["data"].clone();

    let ambig_refs = json!([
        {"artifact_id": r_rep["id"], "sha256": r_rep["sha256"]},
        {"artifact_id": "shared-alias-707", "sha256": seeded.sha1}
    ]);
    let rctx = env.ok(mcp_b, "review_context", json!({
        "project_id": PROJECT, "task_id": TASK_3, "review_request_id": seeded.rr_id,
        "target_manifest_id": seeded.man_id, "gate": "review", "evidence_refs": ambig_refs
    })).await;
    let reqs = &rctx["review_evidence_requirements"];
    assert!(reqs["ambiguous_reference_count"].as_u64().unwrap() > 0, "{reqs}");
    assert!(reqs["disambiguation_guide"].is_string());
    assert!(reqs["eligible_evidence"].as_array().unwrap().len() >= 3);

    let err = try_pass_with_refs(env, mcp_b, (TASK_3, &seeded.rr_id, &seeded.man_id), (&r_claim, &r_tok), &ambig_refs).await;
    assert_ambiguous_review_error(&err, &seeded.att1, &seeded.att2);
}

fn assert_ambiguous_review_error(err: &Value, att1: &str, att2: &str) {
    assert_eq!(err["error"]["code"], "REVIEW_EVIDENCE_MISSING");
    assert!(err["error"]["details"]["ambiguous_reference_count"].as_u64().unwrap() > 0);
    let cands = err["error"]["details"]["ambiguous_references"][0]["candidates"].as_array().unwrap();
    let cand_ids: Vec<&str> = cands.iter().filter_map(|c| c["id"].as_str()).collect();
    assert!(cand_ids.contains(&att1) && cand_ids.contains(&att2), "{cand_ids:?}");
}

async fn submit_pass_with_refs(
    env: &Pass34Env, mcp: &mut Mcp, target: (&str, &str, &str), claim: (&str, &str), refs: &Value,
) -> Value {
    let args = build_pass_args(env, mcp, target, claim, refs).await;
    env.ok(mcp, "review_record", args).await["data"].clone()
}

async fn try_pass_with_refs(
    env: &Pass34Env, mcp: &mut Mcp, target: (&str, &str, &str), claim: (&str, &str), refs: &Value,
) -> Value {
    let args = build_pass_args(env, mcp, target, claim, refs).await;
    env.err(mcp, "review_record", args).await
}

async fn build_pass_args(
    env: &Pass34Env, mcp: &mut Mcp, (task_id, rr_id, man_id): (&str, &str, &str),
    (claim_id, tok): (&str, &str), refs: &Value,
) -> Value {
    let rctx = env.ok(mcp, "review_context", json!({
        "project_id": PROJECT, "task_id": task_id, "review_request_id": rr_id,
        "target_manifest_id": man_id, "gate": "review"
    })).await;
    let contract = &rctx["review_contract"];
    json!({
        "project_id": PROJECT, "attempt_id": claim_id, "claim_token": tok,
        "review_request_id": rr_id, "target_manifest_id": man_id, "gate": "review",
        "verdict": "pass", "final_report": "Verified rubric citation",
        "direction_cursor": rctx["direction_cursor"],
        "checks": [{"name": "rubric_check", "result": "passed", "evidence_refs": refs}],
        "review_assessment": {
            "target_manifest_id": man_id, "contract_sha256": contract["sha256"],
            "acceptance": fill_contract_rows(&contract["acceptance"], "pass", refs),
            "project_requirements": fill_contract_rows(&contract["project_requirements"], "pass", refs),
            "evidence_refs": refs, "instruction_coverage": contract["project_instruction_refs"],
            "all_applicable_project_requirements_assessed": true, "additional_requirements": []
        }
    })
}
