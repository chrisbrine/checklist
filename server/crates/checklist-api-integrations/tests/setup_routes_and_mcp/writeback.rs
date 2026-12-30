//! Missed transitions exercise real admission, review gates, outbox, and the private fake edge.
use super::{fixture::TestHarness, mcp_helper::build_seed_intake_input};
use checklist_integration_writeback::{
    EdgeBridgeExecutor, WritebackOutboxWorker, WritebackWorkerConfig,
};
use checklist_store_integrations::IntakeOutcome;
use serde_json::{Value, json};
use std::sync::Arc;

const METHOD: &str = "integration_writeback_done";

async fn make_link(h: &TestHarness, provider: &str) -> String {
    let (vault, scope) = match provider {
        "gitea" => ("CHECKLIST_GITEA_PAT", "chris/checklist"),
        "github" => ("CHECKLIST_GITHUB_PAT", "acme/checklist"),
        _ => ("CHECKLIST_SENTRY_TOKEN", "acme/checklist"),
    };
    let mut args =
        json!({"provider_id":provider,"setup_method":"vault_reference","vault_secret_name":vault});
    if provider == "gitea" {
        args["host"] = json!("git.nalgrove.home.arpa");
    }
    let (status, conn) = h.owner_command("integration_connect", None, &args).await;
    assert_eq!(status, 200, "{conn}");
    let config = if provider == "sentry" {
        json!({"resolve_on_done":true,"resolve_preference":"plain","comment_style":"fixed_only"})
    } else {
        json!({"close_on_done":true})
    };
    let (status, reply) = h
        .owner_command(
            "integration_link_create",
            Some("proj-a"),
            &json!({"connection_id":conn["data"]["connection"]["id"],"external_scope":scope,
          "write_back_config":config}),
        )
        .await;
    assert_eq!(status, 200, "{reply}");
    reply["data"]["link"]["id"].as_str().unwrap().to_owned()
}

async fn import(h: &TestHarness, link: &str, ext: &str) -> (String, String) {
    let intake = h
        .service
        .store
        .integrations()
        .import_item_atomic(&build_seed_intake_input(h, link, ext))
        .await
        .unwrap();
    let IntakeOutcome::Created { task_id, item, .. } = intake else {
        panic!("expected import")
    };
    (task_id, item.id)
}

async fn complete(h: &TestHarness, task: &str) {
    let mut tx = h.pool.begin().await.unwrap();
    for sql in [
        r#"INSERT INTO checklist.manifests(project_id,id,revision,task_id,digest,acceptance_revision,created_at,details)
           VALUES ('proj-a','manifest',1,$1,decode(repeat('2b',32),'hex'),1,now(),'{"required_gates":["review"]}')"#,
        "UPDATE checklist.tickets SET current_manifest_id='manifest',revision=6,status_id='proj-a-st-d',closed_at=now()
         WHERE project_id='proj-a' AND id=$1",
        r#"INSERT INTO checklist.review_requests(project_id,id,revision,task_id,manifest_id,gate,state,created_at,details)
           VALUES ('proj-a','gate',1,$1,'manifest','review','pass',now(),'{"latest_verdict_id":"pass-1"}')"#,
        "INSERT INTO checklist.reviews(project_id,id,revision,task_id,review_request_id,manifest_id,actor,gate,verdict,created_at)
         VALUES ('proj-a','pass-1',1,$1,'gate','manifest','fixture','review','pass',now())",
    ] {
        sqlx::query(sqlx::AssertSqlSafe(sql)).bind(task).execute(&mut *tx).await.unwrap();
    }
    tx.commit().await.unwrap();
}

async fn select(h: &TestHarness, provider: &str) -> Value {
    let link = make_link(h, provider).await;
    select_link(h, &link).await
}

async fn select_link(h: &TestHarness, link: &str) -> Value {
    let (task, item) = import(h, link, "101").await;
    let (_, other) = import(h, link, "102").await;
    sqlx::query("UPDATE checklist.external_items SET task_id=$1 WHERE id=$2")
        .bind(&task)
        .bind(other)
        .execute(&h.pool)
        .await
        .unwrap();
    complete(h, &task).await;
    json!({"project_id":"proj-a","task_id":task,"expected_revision":6,
        "current_manifest_id":"manifest","link_id":link,"external_item_id":item})
}

async fn call(h: &TestHarness, args: &Value) -> (u16, Value) {
    let (status, reply) = h
        .call_mcp(&h.agent_a_token, METHOD, args.clone(), None, None)
        .await
        .unwrap();
    (status.as_u16(), reply)
}

#[checklist_test_pg::integration_test]
async fn missed_done_delivers_only_the_selected_issue_once_per_provider() {
    for (provider, expected_kind) in [
        ("sentry", "resolve"),
        ("github", "close_completed"),
        ("gitea", "close_completed"),
    ] {
        let h = TestHarness::open().await;
        let args = select(&h, provider).await;
        let ((a, first), (b, second)) = tokio::join!(call(&h, &args), call(&h, &args));
        assert!(
            matches!((a, b), (200, 409) | (409, 200)),
            "{provider} {first} {second}"
        );
        let (id, kind, state): (String, String, String) = sqlx::query_as(
            "SELECT external_item_id,action_kind,state FROM checklist.integration_actions",
        )
        .fetch_one(&h.pool)
        .await
        .unwrap();
        assert_eq!(id, args["external_item_id"]);
        assert_eq!(state, "pending");
        assert_eq!(kind, expected_kind);
        let worker = WritebackOutboxWorker::new(
            h.service.store.integrations().clone(),
            h.service.registry.clone(),
            Arc::new(EdgeBridgeExecutor::new((*h.service.edge).clone())),
            WritebackWorkerConfig::new("missed"),
        );
        let summary = worker.drain_once().await.unwrap();
        assert_eq!(
            (summary.leased, summary.applied),
            (1, 1),
            "{provider} {summary:?}"
        );
        assert_eq!(call(&h, &args).await.0, 409);
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.integration_actions")
            .fetch_one(&h.pool)
            .await
            .unwrap();
        assert_eq!(count, 1);
        let intact: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM checklist.tickets t
            JOIN checklist.reviews r ON r.project_id=t.project_id AND r.task_id=t.id AND r.manifest_id=t.current_manifest_id
            WHERE t.status_id='proj-a-st-d' AND t.revision=6 AND r.id='pass-1' AND r.verdict='pass')")
            .fetch_one(&h.pool).await.unwrap();
        assert!(intact);
        h.teardown().await;
    }
}

#[checklist_test_pg::integration_test]
async fn missed_done_refuses_stale_unreviewed_disabled_and_unauthorized_targets() {
    let h = TestHarness::open().await;
    let args = select(&h, "github").await;
    for (field, value, expected) in [
        ("expected_revision", json!(5), 412),
        ("current_manifest_id", json!("other"), 409),
        ("link_id", json!("other"), 404),
        ("external_item_id", json!("other"), 409),
    ] {
        let mut bad = args.clone();
        bad[field] = value;
        let (status, reply) = call(&h, &bad).await;
        assert_eq!(status, expected, "{field} {reply}");
    }
    h.set_project_rule_changes("proj-a", "owner_only").await;
    let (_, reply) = call(&h, &args).await;
    assert_eq!(reply["error"]["code"], "HUMAN_CHANNEL_REQUIRED", "{reply}");
    h.set_project_rule_changes("proj-a", "allowed").await;
    for sql in [
        r#"UPDATE checklist.manifests SET details='{"required_gates":["review","extra"]}'"#,
        r#"UPDATE checklist.manifests SET details='{"required_gates":["review"]}'; UPDATE checklist.review_requests SET state='pending'"#,
        "UPDATE checklist.review_requests SET state='pass'; UPDATE checklist.tickets SET status_id='proj-a-st-q'",
        r#"UPDATE checklist.tickets SET status_id='proj-a-st-d'; UPDATE checklist.integration_links SET write_back_config='{"close_on_done":false}'"#,
        r#"UPDATE checklist.integration_links SET write_back_config='{"close_on_done":true}',state='paused_restore'"#,
        r#"UPDATE checklist.integration_links SET state='active'; UPDATE checklist.integration_connections SET missing_permissions='["issues:write"]'"#,
    ] {
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
            .execute(&h.pool)
            .await
            .unwrap();
        assert_eq!(call(&h, &args).await.0, 409, "{sql}");
    }
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.integration_actions")
        .fetch_one(&h.pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
    h.teardown().await;
}

#[checklist_test_pg::integration_test]
async fn missed_done_accepts_a_new_import_after_regional_sentry_relink() {
    let h = TestHarness::open().await;
    let old = make_link(&h, "sentry").await;
    // Model a legacy regional account and link in the disposable fixture.
    sqlx::raw_sql(
        "UPDATE checklist.integration_connections SET host='de.sentry.io';
         UPDATE checklist.integration_links SET host='de.sentry.io'",
    )
    .execute(&h.pool)
    .await
    .unwrap();
    let (status, removed) = h
        .owner_command(
            "integration_link_remove",
            Some("proj-a"),
            &json!({"link_id":old,"expected_revision":1}),
        )
        .await;
    assert_eq!(status, 200, "{removed}");
    let link = make_link(&h, "sentry").await;
    let args = select_link(&h, &link).await;
    let hosts: (String, String, String) = sqlx::query_as(
        "SELECT i.host,l.host,c.host FROM checklist.external_items i
         JOIN checklist.integration_links l ON l.id=i.link_id
         JOIN checklist.integration_connections c ON c.id=l.connection_id WHERE i.id=$1",
    )
    .bind(args["external_item_id"].as_str().unwrap())
    .fetch_one(&h.pool)
    .await
    .unwrap();
    assert_eq!(
        hosts,
        (
            "de.sentry.io".into(),
            "de.sentry.io".into(),
            "sentry.io".into()
        )
    );
    let (status, reply) = call(&h, &args).await;
    assert_eq!(status, 200, "{reply}");
    assert_eq!(call(&h, &args).await.0, 409);
    h.teardown().await;
}

#[checklist_test_pg::integration_test]
async fn missed_done_rejects_wrong_code_hosts_and_untrusted_sentry_hosts() {
    for provider in ["github", "gitea", "sentry"] {
        let h = TestHarness::open().await;
        let args = select(&h, provider).await;
        sqlx::query("UPDATE checklist.integration_connections SET host='other.example.com'")
            .execute(&h.pool)
            .await
            .unwrap();
        assert_eq!(call(&h, &args).await.0, 409, "{provider}");
        h.teardown().await;
    }
}
