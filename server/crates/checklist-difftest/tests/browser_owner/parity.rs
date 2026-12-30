//! CL-1034 full Web/Desktop owner parity difftests over private TLS.
use super::*;

#[checklist_test_pg::pg_test]
async fn browser_owner_executes_general_owner_commands_and_reads_over_private_tls() {
    let (f, reader, http, _server) = writer_http_fixture().await;
    let browser = Browser(&http, &reader);
    browser.actions(&ALL_WRITABLE_ACTIONS).await;
    check_project_commands(&browser).await;
    check_installation_and_reads(&browser).await;
    let proof_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.owner_proofs
         WHERE proof_kind = 'browser_authelia_session' AND device_id = $1 AND principal = $2",
    )
    .bind(&reader.credentials.issuer_id)
    .bind(OWNER_PRINCIPAL)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(proof_count, 6);
}

async fn check_project_commands(browser: &Browser<'_>) {
    let created = browser
        .submit_owner(
            "/v1/commands/task_create",
            "task_create",
            Some(PROJECT),
            &json!({"title": "Created from Web", "brief": "Full owner parity", "epic_id": "epic"}),
        )
        .await;
    let task_id = created["result"]["id"].as_str().unwrap().to_owned();
    assert_eq!(created["result"]["title"], "Created from Web");
    let edited = browser
        .submit_owner(
            "/v1/commands/task_edit",
            "task_edit",
            Some(PROJECT),
            &json!({"task_id": task_id, "expected_revision": 1, "patch": {"title": "Edited from Web"}}),
        )
        .await;
    assert_eq!(edited["result"]["title"], "Edited from Web");
    let epic = browser
        .submit_owner("/v1/commands/epic_create", "epic_create", Some(PROJECT), &json!({"name": "Web Epic"}))
        .await;
    assert_eq!(epic["result"]["name"], "Web Epic");
    let triage = browser
        .submit_owner("/v1/commands/triage_create", "triage_create", Some(PROJECT), &json!({"name": "Web Triage"}))
        .await;
    assert_eq!(triage["result"]["name"], "Web Triage");
}

async fn check_installation_and_reads(browser: &Browser<'_>) {
    let new_project = browser
        .submit_owner(
            "/v1/commands/project_create",
            "project_create",
            None,
            &json!({"name": "Created On Web", "key_prefix": "WEB"}),
        )
        .await;
    let new_pid = new_project["result"]["id"].as_str().unwrap();
    let projects = body(browser.read("/v1/projects")).await;
    assert!(
        projects["data"]["projects"].as_array().unwrap().iter().any(|row| row["id"] == new_pid),
        "newly created project must be immediately visible on Web"
    );
    let direction = browser
        .submit(
            MESSAGE,
            &json!({"task_id": "ticket-one", "body": "Owner direction from Web", "requires_action": true}),
        )
        .await;
    assert_eq!(direction["result"]["project_id"], PROJECT);
    assert!(body(browser.read("/v1/service")).await["data"].is_object());
    let providers = body(browser.read("/v1/queries/integration_providers")).await;
    assert!(providers["data"].is_object() || providers["data"].is_array());
    let selector = browser_selector::encode(PROJECT).unwrap();
    assert!(body(browser.read(&format!("/v1/projects/{selector}/settings"))).await["data"].is_object());
}
