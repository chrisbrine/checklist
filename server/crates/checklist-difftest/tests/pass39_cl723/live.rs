//! Isolated PG 19 + loopback MCP live verification for CL-723 across providers,
//! roles, refresh, and live grant additions/revocations.

use checklist_difftest_support::identity::{
    Fixture, Key, PROJECT, machine_approval, native_binding,
};
use checklist_api_registry::registry::{BOUNDED_RAW_BYTES, catalog_capabilities};
use checklist_client::commands::mcp::PROTOCOL;
use checklist_domain::identity::{BrokerBinding, KeyPurpose, MachineApproval, Origin, Permission};
use checklist_store_identity::Credentials;
use serde_json::{Value, json};
use std::{collections::BTreeSet, sync::Arc};
use tokio::{net::TcpListener, sync::Semaphore, task::JoinHandle};
use uuid::Uuid;

const ROUTINE_CAPS: &[&str] = &[
    "project_list",
    "task_context",
    "session_inbox",
    "message_ack",
];
const ADMIN_CAPS: &[(&str, &str)] = &[
    ("policy_get", "policy_get"),
    ("settings_read", "project_settings_get"),
    ("backup_create", "backup_create"),
];

pub(crate) async fn run() {
    if std::env::var_os("CHECKLIST_TEST_DATABASE_URL").is_none() {
        eprintln!("pass39_cl723 PG test skipped: CHECKLIST_TEST_DATABASE_URL unset");
        return;
    }
    let fixture = Fixture::new().await;
    fixture.store.prepare_event_window().await.unwrap();
    let all_caps = all_role_capabilities();
    let (machine_key, machine, base_binding) = enroll_provider_machine(&fixture, &all_caps).await;
    let (mcp_url, server_task) = spawn_mcp(&fixture).await;
    let client = reqwest::Client::new();

    let ctx = LiveCtx {
        fixture: &fixture,
        client: &client,
        mcp_url: &mcp_url,
        machine_key: &machine_key,
        machine: &machine,
        base_binding: &base_binding,
    };
    verify_provider_and_role_catalogs(&ctx).await;
    verify_live_grant_add_and_revoke(&ctx).await;
    server_task.abort();
}

async fn spawn_mcp(fixture: &Fixture) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mcp_url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let registry = fixture.registry(Origin::parse("https://identity.example").unwrap());
    let mcp = registry
        .protect_mcp(registry.routers().mcp)
        .layer(axum::Extension(Arc::new(Semaphore::new(BOUNDED_RAW_BYTES))));
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, mcp).await;
    });
    (mcp_url, handle)
}

struct LiveCtx<'a> {
    fixture: &'a Fixture,
    client: &'a reqwest::Client,
    mcp_url: &'a str,
    machine_key: &'a Key,
    machine: &'a Credentials,
    base_binding: &'a BrokerBinding,
}

impl LiveCtx<'_> {
    async fn enroll(&self, provider: &str, roles: &[&str], caps: Option<&[&str]>) -> Credentials {
        let binding = build_agent_binding(self.base_binding, provider, roles, caps);
        self.fixture
            .agent(self.machine_key, self.machine, &binding)
            .await
    }

    async fn exchange(
        &self,
        token: &str,
        method: &str,
        tool: Option<&str>,
        params: Value,
    ) -> Value {
        let mut params = params;
        params["_meta"] = json!({
            "io.modelcontextprotocol/protocolVersion": PROTOCOL,
            "io.modelcontextprotocol/clientInfo": {"name": "cl723-test", "version": "1"},
            "io.modelcontextprotocol/clientCapabilities": {},
        });
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        let mut req = self
            .client
            .post(self.mcp_url)
            .bearer_auth(token)
            .header("Mcp-Protocol-Version", PROTOCOL)
            .header("Mcp-Method", method)
            .header("Accept", "application/json, text/event-stream")
            .header("content-type", "application/json");
        if let Some(name) = tool {
            req = req.header("Mcp-Name", name);
        }
        let resp = req.body(body.to_string()).send().await.unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::OK, "{method} {tool:?}");
        let bytes = resp.bytes().await.unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    async fn list_tools(&self, token: &str) -> Vec<Value> {
        let reply = self.exchange(token, "tools/list", None, json!({})).await;
        reply["result"]["tools"]
            .as_array()
            .expect("tools/list array")
            .clone()
    }

    async fn call_project_tool(&self, token: &str, name: &str) -> Value {
        let params = json!({"name": name, "arguments": {"project_id": PROJECT}});
        self.exchange(token, "tools/call", Some(name), params).await
    }
}

fn tool_names(tools: &[Value]) -> BTreeSet<String> {
    tools
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_owned())
        .collect()
}

fn assert_clean_catalog(tools: &[Value], label: &str) {
    let prefixes = ["Work: ", "Coordination: ", "Review: ", "Admin: "];
    for tool in tools {
        let name = tool["name"].as_str().unwrap();
        let desc = tool["description"].as_str().unwrap();
        assert!(
            prefixes.iter().any(|p| desc.starts_with(p)),
            "{label}/{name} missing set prefix: {desc}"
        );
        assert!(
            !desc.contains("Checklist coordinates project-scoped"),
            "{label}/{name} repeats session instructions"
        );
        assert!(
            !desc.contains("checklist_conversation_proof"),
            "{label}/{name} repeats proof guidance"
        );
    }
}

fn assert_names(names: &BTreeSet<String>, required: &[&str], excluded: &[&str], label: &str) {
    for tool in required {
        assert!(names.contains(*tool), "{label} missing {tool}");
    }
    for tool in excluded {
        assert!(!names.contains(*tool), "{label} exposed {tool}");
    }
}

async fn verify_worker_providers(ctx: &LiveCtx<'_>) {
    let mut provider_counts = Vec::new();
    for provider in ["codex", "claude", "gemini"] {
        let creds = ctx.enroll(provider, &["worker"], None).await;
        let tools = ctx.list_tools(&creds.access_token).await;
        assert_clean_catalog(&tools, provider);
        assert_names(
            &tool_names(&tools),
            &["service_info", "my_work", "triage_overview", "policy_get"],
            &["review_record", "triage_orchestrate"],
            provider,
        );
        provider_counts.push(tools.len());
    }
    assert!(provider_counts.windows(2).all(|w| w[0] == w[1]));
}

async fn verify_provider_and_role_catalogs(ctx: &LiveCtx<'_>) {
    verify_worker_providers(ctx).await;

    let rev_creds = ctx.enroll("claude", &["reviewer"], None).await;
    let rev_tools = ctx.list_tools(&rev_creds.access_token).await;
    assert_clean_catalog(&rev_tools, "reviewer");
    assert_names(
        &tool_names(&rev_tools),
        &["review_record", "review_context"],
        &["backup_create", "policy_apply"],
        "reviewer",
    );

    let coord_creds = ctx
        .enroll("gemini", &["worker", "orchestrator"], None)
        .await;
    let coord_tools = ctx.list_tools(&coord_creds.access_token).await;
    assert_clean_catalog(&coord_tools, "coordinator");
    assert_names(
        &tool_names(&coord_tools),
        &["triage_orchestrate", "task_bulk_edit"],
        &[],
        "coordinator",
    );
}

fn assert_admin_presence(names: &BTreeSet<String>, present: bool) {
    for (_, tool) in ADMIN_CAPS {
        assert_eq!(names.contains(*tool), present, "admin tool {tool}");
    }
}

async fn assert_policy_forbidden(ctx: &LiveCtx<'_>, token: &str) {
    let reply = ctx.call_project_tool(token, "policy_get").await;
    assert_eq!(
        reply["result"]["structuredContent"]["error"]["code"],
        "FORBIDDEN"
    );
}

async fn verify_live_grant_add_and_revoke(ctx: &LiveCtx<'_>) {
    let creds = ctx.enroll("codex", &["worker"], Some(ROUTINE_CAPS)).await;
    let token = &creds.access_token;

    let baseline = tool_names(&ctx.list_tools(token).await);
    assert_names(&baseline, &["service_info", "task_context"], &[], "base");
    assert_admin_presence(&baseline, false);
    assert_policy_forbidden(ctx, token).await;

    let mut expanded: Vec<&str> = ROUTINE_CAPS.to_vec();
    expanded.extend(ADMIN_CAPS.iter().map(|(cap, _)| *cap));
    update_session_capabilities(ctx.fixture, &creds.issuer_id, &expanded).await;

    let granted = tool_names(&ctx.list_tools(token).await);
    assert!(granted.is_superset(&baseline));
    assert_admin_presence(&granted, true);
    let allowed = ctx.call_project_tool(token, "policy_get").await;
    assert_ne!(allowed["result"]["isError"], true, "{allowed}");

    update_session_capabilities(ctx.fixture, &creds.issuer_id, ROUTINE_CAPS).await;
    assert_eq!(tool_names(&ctx.list_tools(token).await), baseline);
    assert_policy_forbidden(ctx, token).await;
}

async fn update_session_capabilities(fixture: &Fixture, issuer: &str, caps: &[&str]) {
    let payload = json!(caps);
    sqlx::query(
        "UPDATE checklist.project_grants SET capabilities=$3 WHERE project_id=$1 AND issuer_id=$2",
    )
    .bind(PROJECT)
    .bind(issuer)
    .bind(&payload)
    .execute(&fixture.pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE checklist.identity_broker_sessions
         SET attestation=jsonb_set(attestation,'{capabilities}',$2) WHERE session_id=$1",
    )
    .bind(issuer)
    .bind(&payload)
    .execute(&fixture.pool)
    .await
    .unwrap();
}

fn all_role_capabilities() -> Vec<String> {
    let mut caps = BTreeSet::new();
    for role in ["worker", "reviewer", "orchestrator"] {
        caps.extend(catalog_capabilities(role));
    }
    caps.into_iter().map(str::to_owned).collect()
}

fn build_provider_approval(caps: &[String]) -> MachineApproval {
    let mut approval = machine_approval(Permission::Write);
    approval.all_projects = false;
    approval.providers = ["codex".into(), "claude".into(), "gemini".into()].into();
    approval.workspaces[0].capabilities = caps.iter().cloned().collect();
    approval
}

fn build_agent_binding(
    base: &BrokerBinding,
    provider: &str,
    roles: &[&str],
    caps: Option<&[&str]>,
) -> BrokerBinding {
    let mut binding = base.clone();
    binding.provider = provider.into();
    binding.conversation = Uuid::new_v4().to_string();
    binding.roles = roles.iter().map(|r| (*r).to_owned()).collect();
    if let Some(narrow) = caps {
        binding.capabilities = narrow.iter().map(|c| (*c).to_owned()).collect();
    }
    binding
}

async fn enroll_provider_machine(
    fixture: &Fixture,
    caps: &[String],
) -> (Key, Credentials, BrokerBinding) {
    let key = Key::new();
    let approval = build_provider_approval(caps);
    let machine = fixture
        .enroll_machine_target(
            &key,
            key.target("p39-cl723-machine", KeyPurpose::MachineAttestation),
            approval,
        )
        .await;
    let mut binding = native_binding();
    binding.capabilities = caps.iter().cloned().collect();
    (key, machine, binding)
}

#[test]
fn provider_machine_approval_and_bindings_validate_offline() {
    let caps = all_role_capabilities();
    let approval = build_provider_approval(&caps);
    approval.validate().expect("valid multi-provider approval");
    let mut base = native_binding();
    base.capabilities = caps.into_iter().collect();
    let ws = &approval.workspaces[0];
    for (provider, roles) in [
        ("codex", &["worker"][..]),
        ("claude", &["reviewer"][..]),
        ("gemini", &["worker", "orchestrator"][..]),
    ] {
        let binding = build_agent_binding(&base, provider, roles, None);
        binding.validate().expect("valid agent binding");
        assert!(approval.providers.contains(&binding.provider));
        assert_eq!(binding.workspace_id, ws.id);
        assert_eq!(binding.root_ref, ws.root_ref);
        assert_eq!(binding.root_fingerprint, ws.root_fingerprint);
        assert_eq!(binding.binding_scope, ws.binding_scope);
    }
}
