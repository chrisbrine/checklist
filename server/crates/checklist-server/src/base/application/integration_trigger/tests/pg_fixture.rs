//! Disposable PG 19 + mock edge bridge fixture helpers for `pg_tests` (`CL-1030`).

use super::super::*;
use super::random_identity;
use axum::{Json, routing::post};
use checklist_integration_edge::{BridgeSecret, ROUTE_EXECUTE};
use checklist_store_admission::proof::AdmissionKey;
use checklist_store_core::{InitialMode, initialize, migrate};
use checklist_store_integrations::{
    ActionTriggerEvent, ConnectionState, CreateConnectionInput, CreateLinkInput, CredentialKind,
    CredentialStorage, EnqueueActionInput, EpicMode, ExternalVisibility, IntegrationStore,
    LinkFilterConfig, SetupMethodKind, StartMode,
};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::net::TcpListener;
use uuid::Uuid;

pub(super) struct MockEdgeCounts {
    pub(super) list_calls: AtomicUsize,
    pub(super) action_calls: AtomicUsize,
}

impl MockEdgeCounts {
    pub(super) fn snapshot(&self) -> (usize, usize) {
        (
            self.list_calls.load(Ordering::SeqCst),
            self.action_calls.load(Ordering::SeqCst),
        )
    }
}

pub(super) async fn start_mock_edge() -> (
    String,
    BridgeSecret,
    Arc<MockEdgeCounts>,
    tokio::task::JoinHandle<()>,
) {
    let counts = Arc::new(MockEdgeCounts {
        list_calls: AtomicUsize::new(0),
        action_calls: AtomicUsize::new(0),
    });
    let state = Arc::clone(&counts);
    let router = Router::new().route(
        ROUTE_EXECUTE,
        post(move |Json(req): Json<Value>| {
            let state = Arc::clone(&state);
            async move { mock_edge_reply(&state, &req) }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    let secret = BridgeSecret::from_bytes(vec![0x42; 32]).unwrap();
    (url, secret, counts, handle)
}

fn mock_edge_reply(counts: &MockEdgeCounts, req: &Value) -> Json<Value> {
    let op = req["operation"]["op"].as_str().unwrap_or("");
    let result = match op {
        "list_changed_items" => {
            counts.list_calls.fetch_add(1, Ordering::SeqCst);
            json!({
                "op": "list_changed_items",
                "data": { "items": [], "has_more": false, "not_modified": false }
            })
        }
        "apply_action" => {
            counts.action_calls.fetch_add(1, Ordering::SeqCst);
            json!({
                "op": "apply_action",
                "data": {
                    "state": "applied",
                    "applied_via": "executed",
                    "text": "Closed external issue.",
                    "at": "2026-12-29T15:00:00Z"
                }
            })
        }
        other => panic!("unexpected mock edge op: {other}"),
    };
    Json(json!({
        "correlation_id": req["correlation_id"],
        "provider_id": req["provider_id"],
        "result": result
    }))
}

pub(super) struct PgFixture {
    pub(super) store: Arc<Store>,
    pub(super) conn_id: String,
    pub(super) link_id: String,
    pub(super) item_id: String,
    pub(super) action_id: String,
}

pub(super) async fn seed_pg_fixture(pool: &PgPool) -> PgFixture {
    let identity = random_identity();
    migrate(pool, checklist_store_migrations::migrator())
        .await
        .unwrap();
    initialize(pool, identity, InitialMode::Writable)
        .await
        .unwrap();
    sqlx::query(
        "SELECT
             checklist.maintain_event_partition(
                 date_trunc('month', now() AT TIME ZONE 'UTC')::date, true, $1, $2, NULL, NULL
             ),
             checklist.maintain_event_partition(
                 (date_trunc('month', now() AT TIME ZONE 'UTC') + interval '1 month')::date,
                 true, $1, $2, NULL, NULL
             )",
    )
    .bind(identity.server_id)
    .bind(identity.incarnation)
    .execute(pool)
    .await
    .unwrap();
    seed_project_and_ticket(pool).await;
    let store = Arc::new(Store::for_verified_primary(
        pool.clone(),
        identity,
        AdmissionKey::new(&[0x11; 32]),
    ));
    let conn_id = create_test_connection(store.integrations()).await;
    let link_id = create_test_link(store.integrations(), &conn_id).await;
    let item_id = insert_external_item(pool, &link_id).await;
    let action = store
        .integrations()
        .enqueue_action(&sample_action_input(
            &item_id, &link_id, &conn_id, "marker-1",
        ))
        .await
        .unwrap();
    PgFixture {
        store,
        conn_id,
        link_id,
        item_id,
        action_id: action.id,
    }
}

async fn create_test_connection(int: &IntegrationStore) -> String {
    int.create_connection(&CreateConnectionInput {
        provider_id: "github".into(),
        host: "api.github.com".into(),
        account_display: "bot".into(),
        setup_method: SetupMethodKind::Token,
        credential_kind: CredentialKind::FineGrainedPat,
        credential: CredentialStorage::Ciphertext {
            ciphertext: vec![1, 2, 3, 4],
            key_version: 1,
        },
        granted_scopes: vec!["issues:write".into()],
        missing_permissions: Vec::new(),
        permission_summary: "Issues".into(),
        initial_state: ConnectionState::Active,
        reason_code: None,
        expires_at: None,
        created_by: "owner:test".into(),
    })
    .await
    .unwrap()
    .id
}

async fn create_test_link(int: &IntegrationStore, conn_id: &str) -> String {
    int.create_link(&CreateLinkInput {
        project_id: "proj-1".into(),
        connection_id: conn_id.into(),
        provider_id: "github".into(),
        host: "api.github.com".into(),
        external_scope: "acme/app".into(),
        scope_display: "acme/app".into(),
        visibility: ExternalVisibility::Private,
        created_by: "owner:test".into(),
        epic_mode: EpicMode::Existing,
        epic_id: Some("epic-1".into()),
        epic_name_template: None,
        triage_id: None,
        filters: LinkFilterConfig::default(),
        start_mode: StartMode::AllOpen,
        per_run_cap: 25,
        activity_notes_enabled: true,
        write_back_config: json!({"close_on_done": true}),
        webhook_secret_ciphertext: None,
    })
    .await
    .unwrap()
    .id
}

async fn seed_project_and_ticket(pool: &PgPool) {
    let stmts = [
        "INSERT INTO checklist.projects (
             id, revision, name, key_prefix, agent_rule_changes, policy_revision,
             taxonomy_revision, settings_revision, context_revision, closed_days,
             next_ticket_number, next_epic_number, next_triage_number,
             created_at, updated_at, details
         ) VALUES (
             'proj-1', 1, 'Project 1', 'PRJ', 'allowed', 1, 1, 1, 1, 30, 2, 2, 1,
             clock_timestamp(), clock_timestamp(), '{}'::jsonb
         )",
        "INSERT INTO checklist.project_removal_fences VALUES ('proj-1', 0)",
        "INSERT INTO checklist.project_work_fences VALUES ('proj-1')",
        "INSERT INTO checklist.statuses
             (project_id, id, revision, name, category, sort_order, retired, updated_at)
         VALUES ('proj-1', 'st-done', 1, 'Done', 'done', 1, false, clock_timestamp())",
        "INSERT INTO checklist.epics
             (project_id, id, key, revision, name, created_at, updated_at)
         VALUES ('proj-1', 'epic-1', 'PRJ-E1', 1, 'Epic 1', clock_timestamp(), clock_timestamp())",
        "INSERT INTO checklist.tickets
             (project_id, id, key, revision, epic_id, status_id, title, brief, kind,
              readiness, priority, sort_order, created_at, updated_at, closed_at)
         VALUES ('proj-1', 'task-1', 'PRJ-1', 1, 'epic-1', 'st-done', 'Task 1', 'Brief',
                 'work', 'ready', 'normal', 1, clock_timestamp(), clock_timestamp(), clock_timestamp())",
    ];
    for sql in stmts {
        sqlx::query(sql).execute(pool).await.unwrap();
    }
}

async fn insert_external_item(pool: &PgPool, link_id: &str) -> String {
    let item_id = format!("item-{}", Uuid::new_v4());
    sqlx::query(
        "INSERT INTO checklist.external_items
             (id, provider_id, host, external_scope, external_id, regression_generation,
              external_key, short_ref, url, project_id, link_id, task_id, relation_kind,
              disposition, normalized_state, state_label, visibility, first_retrieved_at,
              observed_at, content_sha256, created_at, updated_at)
         VALUES ($1, 'github', 'api.github.com', 'acme/app', '42', 0,
                 'acme/app#42', '#42', 'https://github.com/acme/app/issues/42',
                 'proj-1', $2, 'task-1', 'imported', 'imported', 'open', 'Open', 'private',
                 clock_timestamp(), clock_timestamp(), sha256('snap'::bytea),
                 clock_timestamp(), clock_timestamp())",
    )
    .bind(&item_id)
    .bind(link_id)
    .execute(pool)
    .await
    .unwrap();
    item_id
}

pub(super) fn sample_action_input(
    item_id: &str,
    link_id: &str,
    conn_id: &str,
    marker: &str,
) -> EnqueueActionInput {
    EnqueueActionInput {
        idempotency_marker: marker.into(),
        max_attempts: 5,
        trigger_event: ActionTriggerEvent::Done,
        action_kind: serde_json::from_value(json!("close_completed")).unwrap(),
        comment_body: "Resolved.".into(),
        commit_sha: None,
        project_id: "proj-1".into(),
        task_id: "task-1".into(),
        external_item_id: item_id.into(),
        link_id: link_id.into(),
        connection_id: conn_id.into(),
    }
}
