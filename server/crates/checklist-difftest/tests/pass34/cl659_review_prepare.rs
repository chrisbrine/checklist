//! End-to-end PG 19 + MCP tests for CL-659 (`review_prepare_assessment` template and invalidation).

use super::harness::*;

const PNG_HEAD: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDRpass34image";

pub(crate) async fn run(env: &Pass34Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp) {
    set_project_brief(env).await;
    let tid = "p34-cl659-main";
    env.seed_ticket(tid, "P34-659", "Assessment template ticket", json!([
        {"text": "Unit test passes", "required_proof": ["test"]},
        "Visual layout matches spec"
    ])).await;

    let (m1, rr1, img_id, img_sha) = submit_with_image_and_instructions(env, mcp_a, tid, "cap-659-1").await;
    verify_refusals_for_contributor_and_stale_target(env, mcp_a, mcp_b, (tid, &m1, &rr1)).await;
    verify_review_prepare_and_record(env, mcp_b, (tid, &m1, &rr1), (&img_id, &img_sha)).await;
    verify_prior_approval_invalidation_on_new_manifest(env, mcp_a, mcp_b, tid, &m1).await;
}

async fn verify_review_prepare_and_record(
    env: &Pass34Env, mcp_b: &mut Mcp, (tid, m1, rr1): (&str, &str, &str), (img_id, img_sha): (&str, &str),
) {
    let (rev_claim, rev_tok) = env.claim_review(mcp_b, tid, rr1, m1).await;
    let wrong_target = env.err(mcp_b, "review_prepare_assessment", json!({
        "project_id": PROJECT, "task_id": tid, "target_manifest_id": "wrong-manifest-id"
    })).await;
    assert_eq!(wrong_target["error"]["code"], "REVIEW_TARGET_MISMATCH");

    let rev_rep = env.ok(mcp_b, "review_evidence_add", json!({
        "project_id": PROJECT, "attempt_id": rev_claim, "claim_token": rev_tok,
        "title": "CL-659 independent review report", "body": "Inspected source and screenshot."
    })).await["data"].clone();

    let tmpl = env.ok(mcp_b, "review_prepare_assessment", json!({"project_id": PROJECT, "task_id": tid})).await;
    assert_template_invariants(&tmpl, (m1, img_id, img_sha), rev_rep["id"].as_str().unwrap());

    let filled = fill_draft_review(&tmpl, (&rev_tok, &rev_rep));
    let saved = env.ok(mcp_b, "review_draft_save", filled.clone()).await["data"].clone();
    assert_eq!(saved["draft_verdict"], "pass");
    let rec = env.ok(mcp_b, "review_record", filled).await["data"].clone();
    assert_eq!(rec["verdict"], "pass");
}

async fn set_project_brief(env: &Pass34Env) {
    sqlx::query(
        "UPDATE checklist.projects
         SET details = jsonb_set(details, '{brief}', '\"Enforce strict Pass 34 quality.\"'::jsonb, true)
         WHERE id = $1",
    )
    .bind(PROJECT).execute(&env.fixture.pool).await.unwrap();
}

async fn submit_with_image_and_instructions(
    env: &Pass34Env, mcp_a: &mut Mcp, tid: &str, cap_id: &str,
) -> (String, String, String, String) {
    let (att_id, tok, _) = env.claim_ticket(mcp_a, tid).await;
    let inst_sha = Digest::hash(b"AGENTS.md").to_string();
    let cap_sha = env.seed_verified_capture_with(
        tid, &att_id, cap_id, &["src/ui.rs"],
        json!([{"path": "AGENTS.md", "sha256": inst_sha}]),
    ).await;

    let (img_id, img_sha, _) = env.upload_attachment(&env.worker_a, mcp_a, tid, ("screen.png", PNG_HEAD, None)).await;
    sqlx::query(
        "UPDATE checklist.attachments SET details = details || '{\"evidence_class\":\"image\",\"content_type\":\"image/png\"}'::jsonb
         WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT).bind(&img_id).execute(&env.fixture.pool).await.unwrap();

    let sub = env.submit_manifest(
        mcp_a, tid, (&att_id, &tok),
        json!({
            "kind": "source",
            "source_capture": {"capture_id": cap_id, "sha256": cap_sha},
            "artifact_refs": [{"artifact_id": img_id, "sha256": img_sha}],
            "checks": [{"name": "ui_unit_tests", "result": "passed"}]
        }),
        json!([
            {"item": 0, "evidence_refs": [{"kind": "check", "name": "ui_unit_tests"}]},
            {"item": 1, "evidence_refs": [{"kind": "attachment", "attachment_id": img_id, "sha256": img_sha}]}
        ]),
    ).await;
    (sub["manifest_id"].as_str().unwrap().to_owned(), sub["review_request_ids"][0].as_str().unwrap().to_owned(), img_id, img_sha)
}

async fn verify_refusals_for_contributor_and_stale_target(
    env: &Pass34Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp, (tid, _m1, _rr1): (&str, &str, &str),
) {
    let contrib_err = env.err(mcp_a, "review_prepare_assessment", json!({"project_id": PROJECT, "task_id": tid})).await;
    assert_eq!(contrib_err["error"]["code"], "REVIEW_INDEPENDENCE");

    let no_claim_err = env.err(mcp_b, "review_prepare_assessment", json!({"project_id": PROJECT, "task_id": tid})).await;
    assert_eq!(no_claim_err["error"]["code"], "STALE_CLAIM");
}

fn assert_template_invariants(tmpl: &Value, (m1, img_id, img_sha): (&str, &str, &str), rev_rep_id: &str) {
    assert_template_header_and_draft(tmpl, m1);
    assert_template_assessment(tmpl, m1);
    assert_template_evidence_and_images(tmpl, (m1, img_id, img_sha), rev_rep_id);
}

fn assert_template_header_and_draft(tmpl: &Value, m1: &str) {
    assert_eq!((&tmpl["read_only"], &tmpl["records_verdict"], &tmpl["claim_token_omitted"]), (&json!(true), &json!(false), &json!(true)));
    assert_eq!(tmpl["target"]["target_manifest_id"], m1);
    assert_eq!(tmpl["target"]["contract_sha256"], tmpl["review_contract"]["sha256"]);
    assert_eq!(tmpl["additional_requirements_required"], true);

    let draft = &tmpl["draft_review"];
    assert!(draft.get("claim_token").is_none());
    assert!(draft["verdict"].is_null() && draft["findings"].is_null() && draft["inspected_images"].is_null());
}

fn assert_template_assessment(tmpl: &Value, m1: &str) {
    let assess = &tmpl["draft_review"]["review_assessment"];
    assert_eq!(assess["target_manifest_id"], m1);
    assert_eq!(assess["contract_sha256"], tmpl["review_contract"]["sha256"]);
    assert!(assess["all_applicable_project_requirements_assessed"].is_null());
    assert_eq!(assess["instruction_coverage"][0]["path"], "AGENTS.md");
    assert_eq!(assess["acceptance"][0]["required_proof"], json!(["test"]));
    for sec in ["acceptance", "project_requirements"] {
        let rows = assess[sec].as_array().unwrap();
        assert!(!rows.is_empty());
        for row in rows {
            assert!(row["result"].is_null() && row["rationale"].is_null() && row["evidence_refs"] == json!([]));
        }
    }
}

fn assert_template_evidence_and_images(tmpl: &Value, (m1, img_id, img_sha): (&str, &str, &str), rev_rep_id: &str) {
    let eligible = tmpl["eligible_evidence"].as_array().unwrap();
    assert!(eligible.iter().any(|e| e["artifact_id"] == rev_rep_id && e["source"] == "reviewer_report"), "{eligible:?}");
    assert!(eligible.iter().any(|e| e["source"] == "source_capture"), "{eligible:?}");

    let req_imgs = tmpl["required_inspected_images"].as_array().unwrap();
    assert_eq!(req_imgs.len(), 1);
    assert_eq!((&req_imgs[0]["artifact_id"], &req_imgs[0]["sha256"], &req_imgs[0]["target_manifest_id"]), (&json!(img_id), &json!(img_sha), &json!(m1)));
}

fn fill_draft_review(tmpl: &Value, (rev_tok, rev_rep): (&str, &Value)) -> Value {
    let ev = json!([{"artifact_id": rev_rep["id"], "sha256": rev_rep["sha256"]}]);
    let mut draft = tmpl["draft_review"].clone();
    assert!(draft.get("task_id").is_none(), "draft_review must omit undeclared task_id for direct round-trip");
    draft["claim_token"] = json!(rev_tok);
    draft["verdict"] = json!("pass");
    draft["final_report"] = json!("Filled from review_prepare_assessment template.");
    draft["checks"] = json!([{"name": "template_review_check", "result": "passed", "evidence_refs": ev}]);
    let imgs: Vec<Value> = tmpl["required_inspected_images"].as_array().unwrap().iter().map(|img| json!({
        "artifact_id": img["artifact_id"], "sha256": img["sha256"],
        "target_manifest_id": img["target_manifest_id"]
    })).collect();
    draft["inspected_images"] = json!(imgs);
    draft["findings"] = json!([]);

    let assess = draft["review_assessment"].as_object_mut().unwrap();
    assess.insert("evidence_refs".into(), ev.clone());
    assess.insert("all_applicable_project_requirements_assessed".into(), json!(true));
    for sec in ["acceptance", "project_requirements"] {
        for row in assess.get_mut(sec).unwrap().as_array_mut().unwrap() {
            row["result"] = json!("pass");
            row["rationale"] = json!("Verified against manifest and screenshot.");
            row["evidence_refs"] = ev.clone();
        }
    }
    assess.insert("additional_requirements".into(), json!([{
        "requirement": "Follow AGENTS.md project boundaries",
        "source": "AGENTS.md", "result": "pass",
        "rationale": "Checked AGENTS.md coverage", "evidence_refs": ev
    }]));
    draft
}

async fn verify_prior_approval_invalidation_on_new_manifest(
    env: &Pass34Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp, tid: &str, m1: &str,
) {
    let done = env.ok(mcp_a, "task_get", json!({"project_id": PROJECT, "task_id": tid})).await;
    assert_eq!(done["status_category"], "done");
    env.ok(mcp_a, "task_transition", json!({
        "project_id": PROJECT, "task_id": tid, "action": "reopen",
        "expected_revision": done["revision"], "reason": "Submit follow-up manifest M2"
    })).await;

    let (m2, rr2, _, _) = submit_with_image_and_instructions(env, mcp_a, tid, "cap-659-2").await;
    env.claim_review(mcp_b, tid, &rr2, &m2).await;
    let tmpl2 = env.ok(mcp_b, "review_prepare_assessment", json!({"project_id": PROJECT, "task_id": tid})).await;

    let prior = &tmpl2["prior_target_status"];
    assert_eq!(prior["prior_approval_invalidated"], true, "{prior}");
    assert_eq!(prior["invalidation_reason"], "target_manifest_changed");
    assert_eq!(prior["prior_verdict_manifest_id"], m1);
    let cands = prior["carried_check_candidates"].as_array().unwrap();
    assert!(!cands.is_empty(), "{prior}");
    assert!(cands.iter().all(|c| c["requires_individual_justification"] == true), "{cands:?}");
}
