//! CL-1034 Round 2 regressions over private TLS: F1 long project selectors and F3 browser work-claim vault.
use super::*;

#[checklist_test_pg::pg_test]
async fn browser_owner_work_claim_lifecycle_keeps_claim_token_server_side_and_session_bound() {
    let (f, mut reader, http, _server) = writer_http_fixture().await;
    seed_work_statuses(&f).await;
    verify_checkpoint_cross_session_and_release(&http, &mut reader).await;
    let browser = Browser(&http, &reader);
    verify_validate_and_submit_without_token(&browser).await;
    let long_id = format!("long-{}", "x".repeat(507));
    seed_long_project(&f, &long_id).await;
    let long_sel = browser_selector::encode(&long_id).unwrap();
    assert_eq!(long_sel.len(), 1027);
    let settings = body(browser.read(&format!("/v1/projects/{long_sel}/settings"))).await;
    assert!(settings["data"].is_object());
}

pub(super) async fn seed_work_statuses(f: &Fixture) {
    sqlx::raw_sql(
        "INSERT INTO checklist.statuses (project_id,id,revision,name,category,sort_order)
         VALUES ('project-identity','active',1,'In progress','active',2),
                ('project-identity','review',1,'Review','review',3);",
    )
    .execute(&f.pool)
    .await
    .unwrap();
}

async fn verify_checkpoint_cross_session_and_release(http: &Http, reader: &mut Reader) {
    let (ticket_a, attempt_a, claim_cmd, task_rev, orig_session) =
        setup_initial_browser_claim(http, reader).await;
    verify_cross_session_refusals(http, reader, &ticket_a, &attempt_a, &claim_cmd, task_rev).await;
    reader.session = orig_session;
    verify_original_session_recovery_and_release(
        &Browser(http, reader),
        &ticket_a,
        &attempt_a,
        &claim_cmd,
        task_rev,
    )
    .await;
}

async fn setup_initial_browser_claim(
    http: &Http,
    reader: &mut Reader,
) -> (String, String, String, i64, String) {
    let browser = Browser(http, reader);
    let ticket_a = create_question_ticket(&browser, "Browser Claim Release").await;
    let (attempt_a, claim_cmd, task_rev) = claim_without_leaking_token(&browser, &ticket_a).await;
    let checkpoint = browser
        .submit_owner(
            "/v1/commands/work_checkpoint",
            "work_checkpoint",
            Some(PROJECT),
            &json!({"attempt_id": attempt_a, "progress": "First checkpoint"}),
        )
        .await;
    assert_eq!(checkpoint["result"]["id"], attempt_a);
    assert!(!checkpoint.to_string().contains("claim_token"));
    let orig = std::mem::replace(&mut reader.session, encode_secret(&[9; 16]));
    (ticket_a, attempt_a, claim_cmd, task_rev, orig)
}

async fn verify_cross_session_refusals(
    http: &Http,
    reader: &Reader,
    ticket_a: &str,
    attempt_a: &str,
    claim_cmd: &str,
    task_rev: i64,
) {
    let recover_args = json!({
        "task_id": ticket_a, "expected_revision": task_rev, "attempt_id": attempt_a,
        "expected_attempt_revision": 2, "original_command_id": claim_cmd,
    });
    let other_browser = Browser(http, reader);
    let args = json!({"attempt_id": attempt_a, "progress": "Hijack attempt"});
    let ch =
        body(other_browser.challenge_method("work_checkpoint", Some(PROJECT), &args, None)).await;
    let payload = json!({"project_id": PROJECT, "args": args, "command_id": ch["command_id"]});
    refused(
        other_browser.signed(
            other_browser.post("/v1/commands/work_checkpoint", payload),
            &ch,
        ),
        StatusCode::CONFLICT,
        Some("STALE_CLAIM"),
    )
    .await;
    let rch = body(other_browser.challenge_method(
        "work_claim_recover",
        Some(PROJECT),
        &recover_args,
        None,
    ))
    .await;
    let rpay =
        json!({"project_id": PROJECT, "args": recover_args, "command_id": rch["command_id"]});
    refused(
        other_browser.signed(
            other_browser.post("/v1/commands/work_claim_recover", rpay),
            &rch,
        ),
        StatusCode::FORBIDDEN,
        Some("FORBIDDEN"),
    )
    .await;
}

async fn verify_original_session_recovery_and_release(
    orig: &Browser<'_>,
    ticket_a: &str,
    attempt_a: &str,
    claim_cmd: &str,
    task_rev: i64,
) {
    // Original session's token was NOT rotated by the refused cross-session recovery.
    let still_valid = orig
        .submit_owner("/v1/commands/work_checkpoint", "work_checkpoint", Some(PROJECT), &json!({"attempt_id": attempt_a, "progress": "Unrotated checkpoint"}))
        .await;
    assert_eq!(still_valid["result"]["id"], attempt_a);
    let same_recover_args = json!({
        "task_id": ticket_a, "expected_revision": task_rev, "attempt_id": attempt_a,
        "expected_attempt_revision": 3, "original_command_id": claim_cmd,
    });
    let recovered = orig
        .submit_owner("/v1/commands/work_claim_recover", "work_claim_recover", Some(PROJECT), &same_recover_args)
        .await;
    assert_eq!(recovered["result"]["id"], attempt_a);
    assert!(!recovered.to_string().contains("claim_token"));
    let post_recover = orig
        .submit_owner("/v1/commands/work_checkpoint", "work_checkpoint", Some(PROJECT), &json!({"attempt_id": attempt_a, "progress": "Post-recovery checkpoint"}))
        .await;
    assert_eq!(post_recover["result"]["id"], attempt_a);
    let released = orig
        .submit_owner("/v1/commands/work_release", "work_release", Some(PROJECT), &json!({"attempt_id": attempt_a, "reason": "Finished test"}))
        .await;
    assert_eq!(released["result"]["id"], ticket_a);
}

async fn verify_validate_and_submit_without_token(browser: &Browser<'_>) {
    let ticket_b = create_question_ticket(browser, "Browser Claim Submit").await;
    let (attempt_b, _, _) = claim_without_leaking_token(browser, &ticket_b).await;
    let submit_payload = json!({
        "attempt_id": attempt_b, "task_id": ticket_b, "acceptance_revision": 1,
        "evidence_manifest": {"kind": "decision", "decision": {"text": "Verified from browser"}},
    });
    let filter_bytes = checklist_domain::media_authoring::canonical_query_filter(&json!({"payload": submit_payload})).unwrap();
    let filter_wire = encode_secret(&filter_bytes);
    let mut validate_url = reqwest::Url::parse("https://fixture.invalid/v1/queries/work_validate").unwrap();
    validate_url
        .query_pairs_mut()
        .append_pair("project_id", PROJECT)
        .append_pair("operation", "work_submit")
        .append_pair("filter", &filter_wire);
    let preflight = body(browser.read(&format!("/v1/queries/work_validate?{}", validate_url.query().unwrap()))).await;
    assert_eq!(preflight["data"]["valid"], true, "{preflight}");
    assert!(
        preflight["data"]["checks"].as_array().unwrap().iter().any(|c| c["check"] == "claim_token" && c["status"] == "passed"),
        "expected claim_token check passed: {preflight}"
    );

    let submitted = browser
        .submit_owner("/v1/commands/work_submit", "work_submit", Some(PROJECT), &submit_payload)
        .await;
    assert!(!submitted.to_string().contains("claim_token"));
    assert!(submitted["result"]["manifest_id"].is_string() || submitted["result"]["id"].is_string());
}

async fn create_question_ticket(browser: &Browser<'_>, title: &str) -> String {
    let created = browser
        .submit_owner(
            "/v1/commands/task_create", "task_create", Some(PROJECT),
            &json!({"title": title, "brief": "Browser owner work lifecycle", "epic_id": "epic", "kind": "question", "readiness": "ready"}),
        )
        .await;
    created["result"]["id"].as_str().unwrap().to_owned()
}

async fn claim_without_leaking_token(browser: &Browser<'_>, task_id: &str) -> (String, String, i64) {
    let claimed = browser
        .submit_owner("/v1/commands/work_claim", "work_claim", Some(PROJECT), &json!({"task_id": task_id, "phase": "implementation", "expected_revision": 1}))
        .await;
    assert!(!claimed.to_string().contains("claim_token"), "claim_token must never leak: {claimed}");
    (
        claimed["result"]["id"].as_str().unwrap().to_owned(),
        claimed["command_id"].as_str().unwrap().to_owned(),
        claimed["result"]["task"]["revision"].as_i64().unwrap(),
    )
}

pub(super) async fn seed_long_project(f: &Fixture, id: &str) {
    for sql in [
        "INSERT INTO checklist.projects
         (id,revision,name,key_prefix,agent_rule_changes,policy_revision,taxonomy_revision,settings_revision,
          context_revision,closed_days,next_ticket_number,next_epic_number,next_triage_number)
         VALUES ($1,1,'Long Project','LP','owner_only',1,1,1,1,30,1,1,1)",
        "INSERT INTO checklist.project_work_fences VALUES ($1)",
        "INSERT INTO checklist.project_removal_fences (project_id) VALUES ($1)",
    ] {
        sqlx::query(sql).bind(id).execute(&f.pool).await.unwrap();
    }
}
