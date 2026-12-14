use super::{
    OTHER_PROJECT, PROJECT, binding,
    identity_fixture::{
        Fixture, Key, MACHINE_ID, RECOVERY_TEST_KEY, machine_approval, sign_command,
    },
};
use axum::{http::Extensions, response::IntoResponse};
use checklist_api_registry::registry::{BOUNDED_RAW_BYTES, Config, Registry, catalog_capabilities};
use checklist_client::commands::mcp::PROTOCOL;
use checklist_domain::identity::{
    Audience, BrokerBinding, EnrollmentPurpose, Envelope, KeyPurpose, Origin, Permission,
    encode_secret,
};
use checklist_store_identity::Credentials;
use reqwest::{Client, Method, StatusCode, header};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    sync::{Arc, LazyLock},
};
use tokio::{net::TcpListener, sync::Semaphore, task::JoinHandle};
use uuid::Uuid;

static OUTPUT: LazyLock<Arc<Semaphore>> =
    LazyLock::new(|| Arc::new(Semaphore::new(BOUNDED_RAW_BYTES)));

struct LiveRegistry {
    db: Fixture,
    origin: String,
    http: Client,
    task: JoinHandle<()>,
}

impl Drop for LiveRegistry {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl LiveRegistry {
    async fn start() -> Self {
        let db = Fixture::new().await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let registry = build_registry(&db);
        let routers = registry.routers();
        let app = routers.ordinary.merge(routers.streams).merge(routers.mcp);
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self {
            db,
            origin,
            http: Client::new(),
            task,
        }
    }

    async fn post_json(&self, path: &str, bearer: &str, body: &Value) -> (StatusCode, Value) {
        let reply = self
            .http
            .post(format!("{}{path}", self.origin))
            .bearer_auth(bearer)
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.to_string())
            .send()
            .await
            .unwrap();
        let status = reply.status();
        let text = reply.text().await.unwrap();
        (status, serde_json::from_str(&text).unwrap())
    }

    async fn enroll_agent(&self, machine: &Credentials, key: &Key, spec: &BrokerBinding) -> String {
        let (status, challenge) = self
            .post_json(
                "/v1/auth/agents/challenge",
                &machine.access_token,
                &json!(spec),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{challenge}");
        let mut envelope: Envelope = serde_json::from_value(challenge["data"].clone()).unwrap();
        envelope.command_id = Uuid::new_v4();
        let finish = json!({
            "binding": spec,
            "challenge_id": envelope.challenge_id,
            "command_id": envelope.command_id,
            "signature": key.wire_signature(&envelope),
        });
        let (status, body) = self
            .post_json("/v1/auth/agents/enroll", &machine.access_token, &finish)
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["data"]["access_token"].as_str().unwrap().to_owned()
    }

    async fn mcp(&self, bearer: &str, method: &str, mut params: Value) -> Value {
        params["_meta"]["io.modelcontextprotocol/protocolVersion"] = json!(PROTOCOL);
        params["_meta"]["io.modelcontextprotocol/clientInfo"] =
            json!({"name": "cl633-verify", "version": "1"});
        params["_meta"]["io.modelcontextprotocol/clientCapabilities"] = json!({});
        let mut req = self
            .http
            .post(format!("{}/mcp", self.origin))
            .bearer_auth(bearer)
            .header(header::CONTENT_TYPE, "application/json")
            .header("Mcp-Protocol-Version", PROTOCOL)
            .header("Mcp-Method", method)
            .header(header::ACCEPT, "application/json, text/event-stream");
        if let Some(name) = params["name"].as_str() {
            req = req.header("Mcp-Name", name);
        }
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        let reply = req.body(body.to_string()).send().await.unwrap();
        assert_eq!(reply.status(), StatusCode::OK);
        let text = reply.text().await.unwrap();
        serde_json::from_str(&text).unwrap()
    }
}

fn build_registry(db: &Fixture) -> Registry {
    let (_, wakes) = tokio::sync::watch::channel(());
    Registry::new(
        Config {
            pool: db.pool.clone(),
            store: db.store.clone(),
            identity: db.service.clone(),
            verifier: *RECOVERY_TEST_KEY,
            cursor_key: [11; 32],
            key_version: 1,
            origin: Origin::parse("https://identity.example").unwrap(),
            transfer_origin: None,
            objects: None,
        },
        wakes,
        |_ext: &Extensions, value| (StatusCode::OK, axum::Json(value.clone())).into_response(),
        |_ext: &Extensions, raw| {
            (
                [(axum::http::header::CONTENT_TYPE, "application/json")],
                raw.to_owned(),
            )
                .into_response()
        },
        |_ext: &Extensions, bytes| {
            OUTPUT
                .clone()
                .try_acquire_many_owned(bytes.try_into().ok()?)
                .ok()
        },
    )
}

#[tokio::test]
async fn disabled_contact_routes_omitted_from_live_registry_catalog_and_denied_directly() {
    if std::env::var_os("CHECKLIST_TEST_DATABASE_URL").is_none() {
        return;
    }
    let live = LiveRegistry::start().await;
    assert!(catalog_capabilities("assistant").is_empty());
    let mut full_approval = machine_approval(Permission::Write);
    full_approval.workspaces[0].capabilities = ["full".into()].into();
    let full_key = Key::new();
    let full_machine = live
        .db
        .enroll_approved_machine(MACHINE_ID, &full_key, full_approval)
        .await;
    let full_worker = live
        .enroll_agent(
            &full_machine,
            &full_key,
            &binding("worker", "cl633-full", &["full"]),
        )
        .await;

    let (scoped_worker, reviewer, orchestrator) = enroll_scoped_roles(&live).await;

    for (label, bearer, expect_send) in [
        ("full-worker", full_worker.as_str(), true),
        ("scoped-worker", scoped_worker.as_str(), true),
        ("reviewer", reviewer.as_str(), true),
        ("orchestrator", orchestrator.as_str(), false),
    ] {
        assert_catalog_and_mcp_denials(&live, label, bearer, expect_send).await;
    }
    assert_admitted_send_refused(&live, &full_worker).await;
    assert_historical_http_routes(&live, &scoped_worker).await;
    assert_disabled_grants_refused(&live).await;
}

async fn enroll_scoped_roles(live: &LiveRegistry) -> (String, String, String) {
    let explicit_caps = [
        "message_send",
        "session_list",
        "review_record",
        "triage_orchestrate",
    ];
    let mut approval = machine_approval(Permission::Write);
    approval.workspaces[0].id = "explicit-root".into();
    approval.workspaces[0].capabilities = explicit_caps.iter().map(|cap| (*cap).into()).collect();
    let key = Key::new();
    let machine = live
        .db
        .enroll_approved_machine("cl633-explicit-machine", &key, approval)
        .await;
    let enroll = |role: &str, label: &str, caps: &[&str]| {
        let mut spec = binding(role, label, caps);
        spec.workspace_id = "explicit-root".into();
        spec
    };
    let scoped = live
        .enroll_agent(
            &machine,
            &key,
            &enroll("worker", "cl633-scoped", &["message_send", "session_list"]),
        )
        .await;
    let reviewer = live
        .enroll_agent(
            &machine,
            &key,
            &enroll(
                "reviewer",
                "cl633-reviewer",
                &["message_send", "session_list", "review_record"],
            ),
        )
        .await;
    let orchestrator = live
        .enroll_agent(
            &machine,
            &key,
            &enroll(
                "orchestrator",
                "cl633-orchestrator",
                &["triage_orchestrate", "session_list"],
            ),
        )
        .await;
    (scoped, reviewer, orchestrator)
}

async fn assert_catalog_and_mcp_denials(
    live: &LiveRegistry,
    label: &str,
    bearer: &str,
    expect_send: bool,
) {
    let listed = live.mcp(bearer, "tools/list", json!({})).await;
    let names: BTreeSet<&str> = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert!(names.contains("session_list"), "{label}");
    assert_eq!(names.contains("message_send"), expect_send, "{label}");
    for disabled in ["agent_resolve", "agent_message_send"] {
        assert!(!names.contains(disabled), "{label}/{disabled}");
        for project in [PROJECT, OTHER_PROJECT] {
            let reply = live
                .mcp(
                    bearer,
                    "tools/call",
                    json!({
                        "name": disabled,
                        "arguments": {"project_id": project, "name": "Synthetic"},
                    }),
                )
                .await;
            assert_eq!(reply["result"]["isError"], true, "{label}/{disabled}");
            assert_eq!(
                reply["result"]["structuredContent"]["error"]["code"], "TOOL_UNAVAILABLE",
                "{label}/{disabled}: {reply}"
            );
        }
    }
}

async fn assert_admitted_send_refused(live: &LiveRegistry, full_worker: &str) {
    let admission = live
        .db
        .service
        .mint(full_worker, Audience::Agent)
        .await
        .unwrap();
    let payload = json!({
        "project_id": PROJECT,
        "recipient_target": "synthetic-unavailable",
        "body": "Synthetic",
    });
    let reply = live
        .mcp(
            full_worker,
            "tools/call",
            json!({
                "name": "agent_message_send",
                "arguments": payload,
                "_meta": {
                    "checklist/command-id": admission.command_id.to_string(),
                    "checklist/command-admission": admission.proof(),
                },
            }),
        )
        .await;
    assert_eq!(reply["result"]["isError"], true);
    assert_eq!(
        reply["result"]["structuredContent"]["error"]["code"],
        "TOOL_UNAVAILABLE"
    );
    assert!(!Registry::client_route_allowed(
        &Method::POST,
        "/v1/commands/agent_message_send"
    ));
    let body = json!({
        "project_id": PROJECT,
        "recipient_target": "synthetic-unavailable",
        "body": "Synthetic",
    });
    let http_send = live
        .http
        .post(format!("{}/v1/commands/agent_message_send", live.origin))
        .bearer_auth(full_worker)
        .header(header::CONTENT_TYPE, "application/json")
        .header("Checklist-Command-Id", admission.command_id.to_string())
        .header("Checklist-Command-Admission", admission.proof())
        .body(body.to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(http_send.status(), StatusCode::FORBIDDEN);
}

async fn assert_historical_http_routes(live: &LiveRegistry, scoped_worker: &str) {
    let ok_query = live
        .http
        .get(format!(
            "{}/v1/queries/agent_resolve?project_id={PROJECT}&name=Synthetic",
            live.origin
        ))
        .bearer_auth(scoped_worker)
        .send()
        .await
        .unwrap();
    assert_eq!(ok_query.status(), StatusCode::OK);
    let data: Value = serde_json::from_str(&ok_query.text().await.unwrap()).unwrap();
    assert_eq!(
        data["data"],
        json!({"state": "not_found", "candidates": []})
    );

    let foreign_query = live
        .http
        .get(format!(
            "{}/v1/queries/agent_resolve?project_id={OTHER_PROJECT}&name=Synthetic",
            live.origin
        ))
        .bearer_auth(scoped_worker)
        .send()
        .await
        .unwrap();
    assert_eq!(foreign_query.status(), StatusCode::FORBIDDEN);

    let counts: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM checklist.messages),
                (SELECT count(*) FROM checklist.commands WHERE method='agent_message_send')",
    )
    .fetch_one(&live.db.pool)
    .await
    .unwrap();
    assert_eq!(counts, (0, 0));
}

async fn assert_disabled_grants_refused(live: &LiveRegistry) {
    for capability in ["agent_message_send", "agent_resolve"] {
        let key = Key::new();
        let target = key.target(
            &format!("cl633-{capability}"),
            KeyPurpose::MachineAttestation,
        );
        let mut approval = json!(machine_approval(Permission::Write));
        approval["workspaces"][0]["capabilities"] = json!([capability]);
        let body = json!({
            "purpose": EnrollmentPurpose::MachineEnroll,
            "target": target,
            "machine": approval,
        });
        let signed =
            sign_command(&live.db, "POST /v1/auth/machines/enrollments", None, &body).await;
        let reply = live
            .http
            .post(format!("{}/v1/auth/machines/enrollments", live.origin))
            .bearer_auth(&live.db.owner.access_token)
            .header(header::CONTENT_TYPE, "application/json")
            .header("Checklist-Command-Id", signed.mutation().command_id)
            .header(
                "Checklist-Command-Admission",
                signed.mutation().admission.unwrap(),
            )
            .header("Checklist-Device-Id", &signed.headers.device_id)
            .header(
                "Checklist-Challenge-Id",
                signed.headers.challenge_id.to_string(),
            )
            .header(
                "Checklist-Signature",
                encode_secret(signed.headers.signature.as_bytes()),
            )
            .body(body.to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(reply.status(), StatusCode::BAD_REQUEST, "{capability}");
    }
}
