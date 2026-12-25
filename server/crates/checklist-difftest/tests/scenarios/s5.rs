use crate::{
    assembly::{Assembly, binding, response_bytes, send},
    identity_fixture::{
        Fixture, counted_pool, create_disposable_database, disposable_endpoint, grant_owner_project,
    },
    steps::{rows, text},
};
use checklist_client::commands::mcp::Mcp;
use checklist_store_core::{Identity, InitialMode};
use checklist_store_identity::Credentials;
use checklist_store_records::importer::{digest, hex};
use checklist_store_runtime::Store;
use reqwest::{Method, StatusCode, Url, header};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::{
    env, fs,
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::Command,
};
use uuid::Uuid;

const PROJECT: &str = "fictional-project";
const TICKET: &str = "fictional-ticket";
const ATTACHMENT: &str = "fictional-attachment";
const OWNER: &str = "w2-cutover-owner";
const CAPS: &[&str] = &[
    "task_get",
    "task_context",
    "message_send",
    "session_inbox",
    "attachment_read",
    "attachment_read_release",
    "work_submit",
    "review_record",
];

/// Expected to pass after the catalog family runs.
#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "needs L2: expected to pass after the catalog family runs"
)]
async fn s5_move_and_catalog() {
    let scratch =
        PathBuf::from(env::var_os("CHECKLIST_3I_SCRATCH").expect("disposable 7Aa scratch"));
    assert!(
        scratch.starts_with("/srv/appdata/checklist/move"),
        "S5 needs a disposable ext4 scratch mount below the move workspace root"
    );
    let root = scratch.join(format!("w2-capture-{}", Uuid::new_v4()));
    fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
    let server = import_and_promote(&root).await;
    let (key, machine) = server
        .approve_machine("w2-imported-project", Some(PROJECT), CAPS)
        .await;
    for (roles, name) in [
        (&["worker"][..], "w2-catalog-worker"),
        (&["reviewer"][..], "w2-catalog-reviewer"),
        (&["worker", "reviewer"][..], "w2-catalog-combined"),
    ] {
        let mut binding = binding(roles[0], name, CAPS);
        binding.workspace_id = format!("workspace-{PROJECT}");
        binding.roles = roles.iter().copied().map(str::to_owned).collect();
        let agent = server.enroll(&machine, &key, &binding).await;
        check_public_calls(&server, &agent, roles, name).await;
    }
}

async fn import_and_promote(root: &Path) -> Assembly {
    let endpoint = disposable_endpoint();
    let database = create_disposable_database(&endpoint).await;
    let (pool, _) = counted_pool(endpoint.clone().database(&database)).await;
    Store::migrate(&pool, checklist_store_migrations::migrator())
        .await
        .unwrap();
    let identity = Identity {
        server_id: Uuid::new_v4(),
        incarnation: Uuid::new_v4(),
    };
    Store::initialize(&pool, identity, InitialMode::Importing)
        .await
        .unwrap();
    let service_role = provision_service_role(&pool).await;
    pool.close().await;
    forward_cutover(root, &database, identity, &service_role);
    let (pool, checkouts) = counted_pool(endpoint.database(&database)).await;
    let (mode, enrolled, initialized): (String, String, bool) = sqlx::query_as(
        "SELECT admission_mode, principal::text, initialized
         FROM checklist.installation CROSS JOIN checklist.identity_owner_state",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        (mode.as_str(), enrolled.as_str(), initialized),
        ("writable", OWNER, true)
    );
    remove_fixture_owner(&pool).await;
    let fixture = Fixture::with_owner(pool, identity, checkouts).await;
    grant_owner_project(&fixture.pool, PROJECT).await;
    Assembly::start_with_fixture(fixture).await
}

async fn provision_service_role(pool: &PgPool) -> String {
    let role = format!("s5_service_{}", Uuid::new_v4().simple());
    let sql = format!(
        "CREATE ROLE {role} NOLOGIN;
         GRANT USAGE ON SCHEMA checklist TO {role};
         GRANT SELECT ON checklist.tickets TO {role};"
    );
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
        .execute(pool)
        .await
        .unwrap();
    role
}

fn forward_cutover(root: &Path, database: &str, identity: Identity, service_role: &str) {
    let mut dsn = Url::parse(&env::var("CHECKLIST_TEST_DATABASE_URL").unwrap()).unwrap();
    assert_eq!(dsn.host_str(), Some("127.0.0.1"));
    dsn.set_path(database);
    write_private(&root.join("postgres"), dsn.as_str().as_bytes());
    let binary = PathBuf::from(env::var_os("CHECKLIST_3I_SERVER").unwrap());
    let garage: std::net::SocketAddr = env::var("CHECKLIST_TEST_S3_ADDR").unwrap().parse().unwrap();
    assert!(garage.ip().is_loopback());
    let destination = json!({
        "server": identity.server_id, "incarnation": identity.incarnation,
        "build": hex(&digest(&fs::read(binary).unwrap())),
        "bucket": "checklist-managed", "endpoint": format!("http://{garage}"), "region": "us-east-1"
    });
    write_private(
        &root.join("destination.json"),
        &serde_json::to_vec(&destination).unwrap(),
    );
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/7Ac/s5_forward.py");
    let status = Command::new("python3")
        .arg("-B")
        .arg(script)
        .arg(root)
        .env("PGHOST", "127.0.0.1")
        .env("PGPORT", dsn.port().unwrap().to_string())
        .env("PGUSER", dsn.username())
        .env("PGDATABASE", database)
        .env("PGSSLMODE", "disable")
        .env("S5_SERVICE_ROLE", service_role)
        .status()
        .expect("run the forward move fixture");
    assert!(status.success(), "S5 forward move failed");
}

fn write_private(path: &Path, bytes: &[u8]) {
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .unwrap()
        .write_all(bytes)
        .unwrap();
}

async fn remove_fixture_owner(pool: &PgPool) {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("DELETE FROM checklist.issuer_keys WHERE issuer_id=$1")
        .bind(OWNER)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("DELETE FROM checklist.issuer_bindings WHERE id=$1")
        .bind(OWNER)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("DELETE FROM checklist.identity_owner_state WHERE principal=$1")
        .bind(OWNER)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

async fn check_public_calls(server: &Assembly, agent: &Credentials, roles: &[&str], name: &str) {
    let mut mcp = Mcp::new(server.session(agent));
    // The stdio shim negotiates initialize. The public HTTPS MCP route is stateless.
    let ping = mcp
        .exchange(json!({"jsonrpc":"2.0","id":1,"method":"ping"}))
        .await;
    assert_eq!(
        ping,
        json!({"jsonrpc":"2.0","id":1,"result":{}}),
        "MCP ping reply for {name}"
    );
    assert_role_tools(&mut mcp, roles).await;

    let ticket = call(&mut mcp, "task_get", json!({"key":"FIC-1"})).await;
    assert_eq!(ticket["title"], "Fictional ticket");
    assert_eq!(ticket["id"], TICKET);
    let context = call(&mut mcp, "task_context", json!({"task_id":TICKET})).await;
    assert_eq!(context["task"]["id"], TICKET);
    let note = write(
        &mut mcp,
        "message_send",
        json!({"task_id":TICKET,"body":format!("W2 note from {name}")}),
    )
    .await;
    assert_eq!(note["task_id"], TICKET);
    assert!(note["id"].is_string());
    let inbox = call(&mut mcp, "session_inbox", json!({})).await;
    assert!(inbox["deliveries"].is_array());
    check_imported_attachment(server, &mut mcp).await;
}

async fn assert_role_tools(mcp: &mut Mcp, roles: &[&str]) {
    let mut params = json!({});
    let mut visible = Vec::new();
    for index in 0..16 {
        let response = mcp
            .exchange(json!({"jsonrpc":"2.0","id":10+index,
            "method":"tools/list","params":params}))
            .await;
        let result = &response["result"];
        visible.extend(
            rows(result, "tools")
                .iter()
                .map(|tool| text(tool, "name").to_owned()),
        );
        let Some(cursor) = result["nextCursor"].as_str() else {
            let has = |name: &str| visible.iter().any(|tool| tool == name);
            assert_eq!(has("work_submit"), roles.contains(&"worker"));
            assert_eq!(has("review_record"), roles.contains(&"reviewer"));
            return;
        };
        params["cursor"] = json!(cursor);
    }
    panic!("MCP catalog did not reach its final page");
}

async fn check_imported_attachment(server: &Assembly, mcp: &mut Mcp) {
    let lease = write(
        mcp,
        "attachment_read",
        json!({
            "attachment_id":ATTACHMENT, "representation":"original", "object_version":1,
        }),
    )
    .await;
    assert_eq!(lease["object_version"], 1);
    let get = send(server.transfer(Method::GET, &lease["transfer"])).await;
    assert_eq!(get.status(), StatusCode::PARTIAL_CONTENT);
    let expected = b"7Ab fictional file bytes\n";
    let size = expected.len();
    assert_eq!(
        get.headers()[header::CONTENT_RANGE],
        format!("bytes 0-{}/{size}", size - 1)
    );
    assert_eq!(response_bytes(get).await, expected);
    write(
        mcp,
        "attachment_read_release",
        json!({"read_hold_id":lease["read_hold_id"]}),
    )
    .await;
}

async fn call(mcp: &mut Mcp, method: &str, mut args: Value) -> Value {
    args["project_id"] = json!(PROJECT);
    let result = mcp
        .exchange(
            json!({"jsonrpc":"2.0","id":Uuid::new_v4(),"method":"tools/call",
        "params":{"name":method,"arguments":args}}),
        )
        .await;
    assert_eq!(
        result["result"]["isError"], false,
        "{method}: {} / {}",
        result["error"]["code"], result["result"]["structuredContent"]["error"]["code"]
    );
    let payload = &result["result"]["structuredContent"];
    assert!(
        payload["error"].is_null(),
        "{method} returned {}",
        payload["error"]["code"]
    );
    payload.clone()
}

async fn write(mcp: &mut Mcp, method: &str, args: Value) -> Value {
    let receipt = call(mcp, method, args).await;
    assert_eq!(receipt["command_outcome"], "succeeded", "{method}");
    assert!(
        receipt["command_id"].is_string(),
        "{method} returned no receipt ID"
    );
    assert!(!receipt["data"].is_null(), "{method} returned no data");
    receipt["data"].clone()
}
