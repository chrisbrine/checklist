//! Test-only MCP dispatch helper exercising `checklist-api-integrations` query/command entrypoints.

use axum::http::StatusCode;
use checklist_api_integrations::IntegrationApiService;
use checklist_api_integrations::auth::{parse_client_audience, reject_browser_token};
use checklist_api_integrations::catalog::{IntegrationMcpTool, integration_mcp_tools};
use checklist_api_integrations::commands::{
    CommandInput, check_start_wire_json, dispatch_command, start_check_with_observer,
};
use checklist_api_integrations::error::ApiError;
use checklist_api_integrations::http::receipt_to_wire;
use checklist_api_integrations::queries::dispatch_query;
use checklist_api_integrations::sanitize::reject_raw_credentials_in_json;
use checklist_integration_core::{
    BugStarterFields, ExternalActionKind, ExternalVisibility, NormalizedExternalState, TicketKind,
    TicketPriority,
};
use checklist_store_core::{Identity, InitialMode};
use checklist_store_integrations::{
    ActionTriggerEvent, AtomicIntakeInput, EnqueueActionInput, IntakeOutcome,
};
use checklist_store_runtime::identity::Mutation;
use serde_json::{Map, Value, json};
use sqlx::{AssertSqlSafe, Connection, PgConnection, PgPool, postgres::PgPoolOptions};
use time::OffsetDateTime;
use uuid::Uuid;

use super::fixture::TestHarness;

const BASE_URL_ENV: &str = "CHECKLIST_STORE_TEST_DATABASE_URL";

pub(crate) fn find_integration_tool(name: &str) -> Option<IntegrationMcpTool> {
    integration_mcp_tools().into_iter().find(|t| t.name == name)
}

pub(crate) async fn call_mcp_tool(
    service: &IntegrationApiService,
    access: &str,
    tool_name: &str,
    arguments: Value,
    command_id: Option<&str>,
    admission: Option<&str>,
) -> Result<(StatusCode, Value), ApiError> {
    reject_browser_token(access)?;
    reject_raw_credentials_in_json(&arguments)?;
    let tool = find_integration_tool(tool_name).ok_or_else(|| ApiError::not_found("tool"))?;
    let mut obj = match arguments {
        Value::Object(m) => m,
        Value::Null => Map::new(),
        _ => return Err(ApiError::invalid_input(Some("arguments"), "must be object")),
    };
    let body_cid = take_opt_str(&mut obj, "command_id")?;
    validate_keys(&tool.input_schema, &obj)?;
    if tool.read_only {
        let data = dispatch_query(service, access, tool_name, &Value::Object(obj)).await?;
        return Ok((StatusCode::OK, json!({ "data": data })));
    }
    dispatch_mcp_cmd(
        service,
        access,
        tool_name,
        obj,
        (command_id, body_cid, admission),
    )
    .await
}

async fn dispatch_mcp_cmd(
    service: &IntegrationApiService,
    access: &str,
    method: &str,
    mut obj: Map<String, Value>,
    (h_id, b_id, adm): (Option<&str>, Option<String>, Option<&str>),
) -> Result<(StatusCode, Value), ApiError> {
    let project_id = take_opt_str(&mut obj, "project_id")?;
    let (cid, admission) = resolve_admission(service, access, h_id, b_id, adm).await?;
    let args = Value::Object(obj);
    let input = CommandInput {
        access,
        method,
        project_id: project_id.as_deref(),
        args: &args,
        mutation: Mutation {
            command_id: &cid,
            admission: admission.as_deref(),
            signature: None,
        },
    };
    if method == "integration_check_start" {
        return Ok(check_start_wire_json(
            &start_check_with_observer(service, input).await?,
        ));
    }
    Ok(receipt_to_wire(&dispatch_command(service, input).await?))
}

async fn resolve_admission(
    service: &IntegrationApiService,
    access: &str,
    h_id: Option<&str>,
    b_id: Option<String>,
    adm: Option<&str>,
) -> Result<(String, Option<String>), ApiError> {
    let explicit = match (h_id, b_id) {
        (Some(a), Some(b)) if a != b => {
            return Err(ApiError::invalid_input(
                Some("command_id"),
                "conflicting command_id",
            ));
        }
        (Some(a), _) => Some(a.to_owned()),
        (None, b) => b,
    };
    if let Some(id) = explicit {
        return Ok((id, adm.map(str::to_owned)));
    }
    let minted = service
        .identity
        .mint(access, parse_client_audience(access)?)
        .await?;
    Ok((
        minted.command_id.to_string(),
        Some(minted.proof().to_owned()),
    ))
}

fn take_opt_str(map: &mut Map<String, Value>, k: &str) -> Result<Option<String>, ApiError> {
    match map.remove(k) {
        Some(Value::String(s)) => Ok(Some(s)),
        Some(Value::Null) | None => Ok(None),
        Some(_) => Err(ApiError::invalid_input(Some(k), "must be string")),
    }
}

fn validate_keys(schema: &Value, obj: &Map<String, Value>) -> Result<(), ApiError> {
    let props = schema["properties"].as_object();
    for k in obj.keys() {
        if props.is_none_or(|p| !p.contains_key(k)) {
            return Err(ApiError::invalid_input(Some(k), "undeclared parameter"));
        }
    }
    Ok(())
}

pub(crate) async fn open_disposable_db() -> (PgPool, String, String, Identity) {
    let admin_url = std::env::var(BASE_URL_ENV)
        .expect("set CHECKLIST_STORE_TEST_DATABASE_URL to disposable loopback PG 19");
    let db_name = format!("cl751_{}", Uuid::new_v4().simple());
    let tenant_url = build_tenant_url(&admin_url, &db_name);
    create_tenant_database(&admin_url, &db_name).await;
    let pool = PgPoolOptions::new()
        .max_connections(8)
        .connect(&tenant_url)
        .await
        .expect("connect tenant db");
    let identity = migrate_and_boot_tenant(&pool).await;
    (pool, admin_url, db_name, identity)
}

fn build_tenant_url(admin_url: &str, db_name: &str) -> String {
    let (prefix, suffix) = admin_url
        .split_once("/checklist_2b")
        .expect("expected loopback /checklist_2b URL");
    assert!(
        prefix.starts_with("postgresql://postgres@127.0.0.1:")
            || prefix.starts_with("postgres://postgres@127.0.0.1:"),
        "expected loopback PG 19 URL, got {admin_url}"
    );
    format!("{prefix}/{db_name}{suffix}")
}

async fn create_tenant_database(admin_url: &str, db_name: &str) {
    let admin = PgPoolOptions::new()
        .max_connections(1)
        .connect(admin_url)
        .await
        .expect("connect admin db");
    let major: i32 =
        sqlx::query_scalar("SELECT current_setting('server_version_num')::int / 10000")
            .fetch_one(&admin)
            .await
            .expect("read pg major version");
    assert_eq!(major, 19, "PostgreSQL 19 is required for CL-751 tests");
    sqlx::raw_sql(AssertSqlSafe(format!("CREATE DATABASE {db_name}")))
        .execute(&admin)
        .await
        .expect("create disposable tenant db");
    admin.close().await;
}

async fn migrate_and_boot_tenant(pool: &PgPool) -> Identity {
    let identity = Identity {
        server_id: Uuid::new_v4(),
        incarnation: Uuid::new_v4(),
    };
    checklist_store_core::migrate(pool, checklist_store_migrations::migrator())
        .await
        .expect("apply migrations");
    checklist_store_core::initialize(pool, identity, InitialMode::Writable)
        .await
        .expect("initialize store");
    identity
}

pub(crate) async fn drop_disposable_db(admin_url: &str, db_name: &str) {
    let mut conn = PgConnection::connect(admin_url)
        .await
        .expect("connect admin db for teardown");
    let drop_stmt = format!("DROP DATABASE IF EXISTS \"{db_name}\" WITH (FORCE)");
    sqlx::raw_sql(AssertSqlSafe(drop_stmt))
        .execute(&mut conn)
        .await
        .expect("drop disposable tenant db");
    conn.close().await.expect("close admin db connection");
}

pub(crate) async fn seed_imported_ticket_and_action(
    h: &TestHarness,
    conn_id: &str,
    link_id: &str,
    ext_id: &str,
    marker: &str,
) -> (String, String) {
    let intake = h
        .service
        .store
        .integrations()
        .import_item_atomic(&build_seed_intake_input(h, link_id, ext_id))
        .await
        .unwrap();
    let IntakeOutcome::Created { task_id, item, .. } = intake else {
        panic!("expected Created");
    };
    let _ = h
        .service
        .store
        .integrations()
        .enqueue_action(&EnqueueActionInput {
            project_id: "proj-a".into(),
            task_id: task_id.clone(),
            external_item_id: item.id.clone(),
            link_id: link_id.into(),
            connection_id: conn_id.into(),
            trigger_event: ActionTriggerEvent::Done,
            action_kind: ExternalActionKind::CloseCompleted,
            idempotency_marker: marker.into(),
            comment_body: "Fixed.".into(),
            commit_sha: None,
            max_attempts: 5,
        })
        .await
        .unwrap();
    (task_id, item.id)
}

fn build_seed_intake_input(h: &TestHarness, link_id: &str, ext_id: &str) -> AtomicIntakeInput {
    AtomicIntakeInput {
        link_id: link_id.into(),
        store_incarnation: h.service.store.identity().incarnation,
        default_triage_name: "GitHub Issues".into(),
        external_id: ext_id.into(),
        external_key: format!("acme/checklist#{ext_id}"),
        short_ref: format!("#{ext_id}"),
        url: format!("https://github.com/acme/checklist/issues/{ext_id}"),
        title: format!("Imported issue {ext_id}"),
        brief: "Details.".into(),
        kind: TicketKind::Bug,
        priority: TicketPriority::Normal,
        starter_fields: BugStarterFields::default(),
        extra_tag_ids: Vec::new(),
        related_task_ids: Vec::new(),
        normalized_state: NormalizedExternalState::Open,
        state_label: "Open".into(),
        visibility: ExternalVisibility::Private,
        counts: None,
        last_external_updated_at: Some(OffsetDateTime::now_utc()),
        observed_at: OffsetDateTime::now_utc(),
        content_sha256: [5u8; 32],
        snapshot_attachment_id: None,
        regression_of_resolved: false,
    }
}
