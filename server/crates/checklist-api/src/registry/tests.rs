use super::{Config, Registry};
use axum::{
    extract::Request,
    http::{Extensions, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use checklist_domain::identity::{Audience, Digest, Origin, encode_secret};
use checklist_store::{
    Store,
    admission::AdmissionKey,
    base::{Identity, InitialMode},
    identity::IdentityService,
};
use serde_json::{Value, json};
use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::{
    str::FromStr,
    sync::{Arc, LazyLock},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{Semaphore, watch},
};
use uuid::Uuid;

const PROJECT: &str = "core-a-project";
const VERIFIER: [u8; 32] = [97; 32];
const WORKER: &str = "core-a-worker";
const REVIEWER: &str = "core-a-reviewer";
const ORCHESTRATOR: &str = "core-a-orchestrator";

static OUTPUT: LazyLock<Arc<Semaphore>> =
    LazyLock::new(|| Arc::new(Semaphore::new(8 * 1024 * 1024)));

#[derive(Clone, Copy)]
struct RefuseOutput(StatusCode);

fn raw(ext: &Extensions, data: &str) -> Response {
    if let Some(refuse) = ext.get::<RefuseOutput>() {
        return refuse.0.into_response();
    }
    (
        [(axum::http::header::CONTENT_TYPE, "application/json")],
        data.to_owned(),
    )
        .into_response()
}

struct Fixture {
    pool: PgPool,
    service: Arc<IdentityService>,
    identity: Identity,
    port: u16,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Fixture {
    async fn start() -> Option<Self> {
        let Ok(dsn) = std::env::var("CHECKLIST_TEST_DATABASE_URL") else {
            eprintln!("registry test skipped: CHECKLIST_TEST_DATABASE_URL unset");
            return None;
        };
        let options = PgConnectOptions::from_str(&dsn).expect("valid disposable test endpoint");
        assert_eq!(options.get_host(), "127.0.0.1");
        let control = PgPoolOptions::new()
            .connect_with(options.clone())
            .await
            .expect("connect disposable PostgreSQL");
        let database = format!("core_a_{}", Uuid::new_v4().simple());
        sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {database}")))
            .execute(&control)
            .await
            .unwrap();
        control.close().await;
        let pool = PgPoolOptions::new()
            .connect_with(options.database(&database))
            .await
            .unwrap();
        Store::migrate(&pool).await.unwrap();
        let identity = Identity {
            server_id: Uuid::new_v4(),
            incarnation: Uuid::new_v4(),
        };
        Store::initialize(&pool, identity, InitialMode::Writable)
            .await
            .unwrap();
        let store = Arc::new(Store::for_verified_primary(
            pool.clone(),
            identity,
            AdmissionKey::new(&[3; 32]),
        ));
        store.prepare_event_window().await.unwrap();
        let origin = Origin::parse("https://checklist.test").unwrap();
        let (service, _) =
            IdentityService::new(store.clone(), origin.clone(), &VERIFIER, 1).unwrap();
        let service = Arc::new(service);
        let (_, wakes) = watch::channel(());
        let registry = Registry::new(
            Config {
                pool: pool.clone(),
                store,
                origin,
                identity: service.clone(),
                verifier: VERIFIER,
                cursor_key: [5; 32],
                key_version: 1,
                transfer_origin: None,
                objects: None,
            },
            wakes,
            |ext, value| raw(ext, &value.to_string()),
            raw,
            |ext, bytes| {
                if ext.get::<RefuseOutput>().is_some() {
                    return None;
                }
                OUTPUT
                    .clone()
                    .try_acquire_many_owned(bytes.try_into().ok()?)
                    .ok()
            },
        );
        let routers = registry.routers();
        let app = routers
            .ordinary
            .merge(routers.streams)
            .merge(routers.mcp)
            .layer(middleware::from_fn(
                |mut request: Request, next: Next| async move {
                    let refusal = match request
                        .headers()
                        .get("x-core-test-budget")
                        .and_then(|v| v.to_str().ok())
                    {
                        Some("small") => Some(StatusCode::PAYLOAD_TOO_LARGE),
                        Some("full") => Some(StatusCode::TOO_MANY_REQUESTS),
                        _ => None,
                    };
                    if let Some(status) = refusal {
                        request.extensions_mut().insert(RefuseOutput(status));
                    }
                    next.run(request).await
                },
            ));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        sqlx::query(
            "INSERT INTO checklist.projects(id,revision,name,key_prefix,agent_rule_changes,
                policy_revision,taxonomy_revision,settings_revision,context_revision,closed_days,
                next_ticket_number,next_epic_number,next_triage_number)
             VALUES ($1,1,'Core A fixture','CORE','allowed',1,1,1,1,30,1,1,1)",
        )
        .bind(PROJECT)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO checklist.project_removal_fences(project_id) VALUES ($1)")
            .bind(PROJECT)
            .execute(&pool)
            .await
            .unwrap();
        Some(Self {
            pool,
            service,
            identity,
            port,
            server,
        })
    }

    async fn agent(&self, id: &str, role: &str, capabilities: &[&str]) -> String {
        let machine = format!("{id}-machine");
        let workspace = format!("{id}-workspace");
        let digest = Digest::hash(b"synthetic root");
        let caps = json!(capabilities);
        let binding = json!({
            "provider":"codex","native_installation":"synthetic-installation","conversation":id,
            "subagent":null,"parent_session":null,"workspace_id":workspace,"root_ref":"synthetic-root",
            "root_fingerprint":digest,"binding_scope":workspace,"roles":[role],"capabilities":caps,
        });
        let mut tx = self.pool.begin().await.unwrap();
        sqlx::query(
            "INSERT INTO checklist.issuer_bindings (id,principal,kind,generation,created_at)
             VALUES ($1,$1,'machine',1,statement_timestamp()),($2,$2,'agent_session',1,statement_timestamp())",
        ).bind(&machine).bind(id).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO checklist.identity_machines(issuer_id,providers) VALUES ($1,'[\"codex\"]')")
            .bind(&machine).execute(&mut *tx).await.unwrap();
        sqlx::query(
            "INSERT INTO checklist.workspace_grants(id,project_id,machine_id,revision,root_ref,root_fingerprint,binding_scope,permission)
             VALUES ($1,$2,$3,1,'synthetic-root',$4,$1,'write')",
        ).bind(&workspace).bind(PROJECT).bind(&machine).bind(digest.as_bytes())
         .execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO checklist.identity_workspace_capabilities(workspace_id,capabilities) VALUES ($1,$2)")
            .bind(&workspace).bind(&caps).execute(&mut *tx).await.unwrap();
        sqlx::query(
            "INSERT INTO checklist.project_grants(project_id,issuer_id,generation,workspace_id,capabilities)
             VALUES($1,$2,1,NULL,$5),($1,$3,1,$4,$5)",
        ).bind(PROJECT).bind(&machine).bind(id).bind(&workspace).bind(&caps)
         .execute(&mut *tx).await.unwrap();
        sqlx::query(
            "INSERT INTO checklist.sessions(id,revision,principal,machine_id,provider,
                native_installation,native_conversation_id,authorization_generation,state)
             VALUES($1,1,$1,$2,'codex','synthetic-installation',$1,1,'active')",
        )
        .bind(id)
        .bind(&machine)
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO checklist.session_projects(project_id,session_id,workspace_id,generation,status,inbox_ordinal)
             VALUES($1,$2,$3,1,'active',0)",
        ).bind(PROJECT).bind(id).bind(&workspace).execute(&mut *tx).await.unwrap();
        sqlx::query(
            "INSERT INTO checklist.identity_broker_sessions(session_id,machine_generation,workspace_id,workspace_revision,machine_grant_generation,attestation)
             VALUES($1,1,$2,1,1,$3)",
        ).bind(id).bind(&workspace).bind(binding).execute(&mut *tx).await.unwrap();
        let family = Uuid::new_v4();
        let token_id = Uuid::new_v4();
        let secret: [u8; 32] = Digest::hash(token_id.as_bytes())
            .as_bytes()
            .try_into()
            .unwrap();
        let verifier = synthetic_verifier(self.identity, token_id, &secret);
        sqlx::query(
            "INSERT INTO checklist.identity_token_families(id,issuer_id,incarnation,authority_epoch)
             VALUES($1,$2,$3,1)",
        ).bind(family).bind(id).bind(self.identity.incarnation).execute(&mut *tx).await.unwrap();
        sqlx::query(
            "INSERT INTO checklist.auth_tokens(id,family_id,issuer_id,issuer_generation,audience,kind,
                verifier,verifier_version,expires_at,absolute_expires_at)
             VALUES($1,$2,$3,1,'agent','access',$4,1,now()+interval '10 min',now()+interval '1 hour')",
        ).bind(token_id).bind(family).bind(id).bind(verifier.as_bytes())
         .execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
        format!("agent.access.{token_id}.{}", encode_secret(&secret))
    }

    async fn request(&self, request: &str, body: &str) -> (u16, String) {
        let mut socket = TcpStream::connect(("127.0.0.1", self.port)).await.unwrap();
        let wire = format!(
            "{request}\r\nHost: 127.0.0.1\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        socket.write_all(wire.as_bytes()).await.unwrap();
        let mut response = String::new();
        tokio::time::timeout(
            std::time::Duration::from_secs(15),
            socket.read_to_string(&mut response),
        )
        .await
        .unwrap()
        .unwrap();
        let (head, body) = response.split_once("\r\n\r\n").unwrap();
        let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
        (status, body.to_owned())
    }

    async fn call(
        &self,
        token: &str,
        method: &str,
        args: Value,
        transport: &str,
        refusal: &str,
    ) -> Value {
        self.rpc(token, "tools/call", Some(method), args, transport, refusal)
            .await["result"]["structuredContent"]
            .clone()
    }

    async fn rpc(
        &self,
        token: &str,
        method: &str,
        name: Option<&str>,
        args: Value,
        transport: &str,
        refusal: &str,
    ) -> Value {
        let mut request = format!(
            "POST /mcp HTTP/1.1\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nAccept: {transport}\r\nMcp-Protocol-Version: 2026-07-28\r\nMcp-Method: {method}\r\nX-Core-Test-Budget: {refusal}"
        );
        let mut params = json!({"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}});
        if let Some(name) = name {
            request.push_str(&format!("\r\nMcp-Name: {name}"));
            params["name"] = json!(name);
            params["arguments"] = args;
        }
        let body = json!({"jsonrpc":"2.0","id":41,"method":method,"params":params}).to_string();
        let (status, wire) = self.request(&request, &body).await;
        assert_eq!(status, 200);
        let data = if transport == "text/event-stream" {
            wire.strip_prefix("event: message\ndata: ")
                .unwrap()
                .trim_end()
        } else {
            &wire
        };
        let data: Value = serde_json::from_str(data).unwrap();
        assert_eq!(data["id"], 41);
        data
    }
}

fn synthetic_verifier(identity: Identity, token: Uuid, secret: &[u8; 32]) -> Digest {
    // Token-sealing fixture for a generated disposable credential.
    let mut message = b"checklist:identity:verifier:v1\0".to_vec();
    message.extend_from_slice(identity.server_id.as_bytes());
    message.extend_from_slice(identity.incarnation.as_bytes());
    message.extend_from_slice(token.as_bytes());
    message.extend_from_slice(b"token:agent:access\0");
    message.extend_from_slice(secret);
    hmac(&VERIFIER, &message)
}

fn hmac(key: &[u8], message: &[u8]) -> Digest {
    assert!(key.len() <= 64);
    let mut inner = vec![0x36; 64];
    let mut outer = vec![0x5c; 64];
    for ((inner, outer), key) in inner.iter_mut().zip(&mut outer).zip(key) {
        *inner ^= key;
        *outer ^= key;
    }
    inner.extend_from_slice(message);
    outer.extend_from_slice(Digest::hash(&inner).as_bytes());
    Digest::hash(&outer)
}

const JSON: &str = "application/json";
const SSE: &str = "text/event-stream";

async fn send_note(fixture: &Fixture, token: &str, recipient: &str, body: &str) -> Value {
    let admission = fixture.service.mint(token, Audience::Agent).await.unwrap();
    let (status, wire) = fixture
        .request(
            &format!(
                "POST /v1/commands/message_send HTTP/1.1\r\nAuthorization: Bearer {token}\r\n\
         Content-Type: application/json\r\nChecklist-Command-Admission: {}",
                admission.proof()
            ),
            &json!({"project_id":PROJECT,"command_id":admission.command_id.to_string(),"body":body,
        "recipient":{"kind":"session","session_id":recipient}})
            .to_string(),
        )
        .await;
    assert_eq!(status, 200, "{wire}");
    serde_json::from_str(&wire).unwrap()
}

#[tokio::test]
async fn assembled_pickup_and_ack_match_live_broker_roles() {
    let Some(fixture) = Fixture::start().await else {
        return;
    };
    let sender = fixture
        .agent("core-a-sender", "worker", &["message_send"])
        .await;
    for (session, role) in [
        (WORKER, "worker"),
        (REVIEWER, "reviewer"),
        (ORCHESTRATOR, "orchestrator"),
    ] {
        let token = fixture
            .agent(session, role, &["session_inbox", "message_ack"])
            .await;
        let sent = send_note(&fixture, &sender, session, "One scoped note").await;
        let list = fixture
            .rpc(&token, "tools/list", None, Value::Null, JSON, "")
            .await;
        for name in ["session_inbox", "message_ack"] {
            assert!(
                list["result"]["tools"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|tool| tool["name"] == name),
                "{role} {name}"
            );
        }
        let pickup = fixture
            .call(
                &token,
                "session_inbox",
                json!({"project_id":PROJECT}),
                JSON,
                "",
            )
            .await;
        let delivery = &pickup["deliveries"][0];
        assert_eq!(delivery["recipient_session_id"], session);
        assert_eq!(delivery["message_id"], sent["data"]["id"]);
        let admission = fixture.service.mint(&token, Audience::Agent).await.unwrap();
        let (status, wire) = fixture.request(&format!(
            "POST /v1/commands/message_ack HTTP/1.1\r\nAuthorization: Bearer {token}\r\n\
             Content-Type: application/json\r\nChecklist-Command-Admission: {}", admission.proof()
        ), &json!({"project_id":PROJECT,"command_id":admission.command_id.to_string(),"delivery_id":delivery["id"]}).to_string()).await;
        assert_eq!(status, 200, "{wire}");
        let result: Value = serde_json::from_str(&wire).unwrap();
        assert_eq!(result["data"]["state"], "acknowledged");

        sqlx::query("UPDATE checklist.project_grants SET capabilities='[]' WHERE project_id=$1 AND issuer_id=$2")
            .bind(PROJECT).bind(session).execute(&fixture.pool).await.unwrap();
        let denied = fixture
            .call(
                &token,
                "session_inbox",
                json!({"project_id":PROJECT}),
                JSON,
                "",
            )
            .await;
        assert_eq!(denied["error"]["code"], "FORBIDDEN");
        let status: (i64, i64) = sqlx::query_as(
            "SELECT count(*),count(*) FILTER(WHERE state='acknowledged') FROM checklist.deliveries
             WHERE project_id=$1 AND recipient_session_id=$2",
        )
        .bind(PROJECT)
        .bind(session)
        .fetch_one(&fixture.pool)
        .await
        .unwrap();
        assert_eq!(status, (1, 1));
        sqlx::query(
            "UPDATE checklist.project_grants SET generation=generation+1,
                 capabilities='[\"session_inbox\",\"message_ack\"]'
             WHERE project_id=$1 AND issuer_id=$2",
        )
        .bind(PROJECT)
        .bind(session)
        .execute(&fixture.pool)
        .await
        .unwrap();
        let pickup = fixture
            .call(
                &token,
                "session_inbox",
                json!({"project_id":PROJECT}),
                JSON,
                "",
            )
            .await;
        assert_eq!(pickup["deliveries"], json!([]));
    }
}

#[tokio::test]
async fn assembled_inbox_stops_before_the_next_page_after_refusal() {
    let Some(fixture) = Fixture::start().await else {
        return;
    };
    let sender = fixture.agent(WORKER, "worker", &["message_send"]).await;
    let token = fixture.agent(REVIEWER, "worker", &["session_inbox"]).await;
    // Both transports must fit the complete reply. Deliveries after the byte bound
    // deliberately include an unparseable carried content row.
    let first = send_note(&fixture, &sender, REVIEWER, &"\x07".repeat(31_000)).await;
    for _ in 0..6 {
        send_note(&fixture, &sender, REVIEWER, &"\x07".repeat(31_000)).await;
    }
    for _ in 0..10 {
        send_note(&fixture, &sender, REVIEWER, "Small carried note").await;
    }
    let later = send_note(&fixture, &sender, REVIEWER, "Late malformed projection").await;
    sqlx::query("UPDATE checklist.messages SET content_source='not-json' WHERE id=$1")
        .bind(later["data"]["id"].as_str().unwrap())
        .execute(&fixture.pool)
        .await
        .unwrap();
    let mcp = fixture
        .call(
            &token,
            "session_inbox",
            json!({"project_id":PROJECT}),
            JSON,
            "",
        )
        .await;
    assert_eq!(mcp["error"]["code"], "RESULT_TOO_LARGE");
    let route =
        format!("GET /v1/projects/{PROJECT}/inbox HTTP/1.1\r\nAuthorization: Bearer {token}");
    let (status, body) = fixture.request(&route, "").await;
    assert_eq!(status, 413);
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["error"]["code"],
        "RESULT_TOO_LARGE"
    );
    let first_id = first["data"]["id"].as_str().unwrap();
    sqlx::query(
        "UPDATE checklist.deliveries SET state='fenced' WHERE project_id=$1 AND message_id<>$2",
    )
    .bind(PROJECT)
    .bind(first_id)
    .execute(&fixture.pool)
    .await
    .unwrap();
    let (status, body) = fixture.request(&route, "").await;
    assert_eq!(status, 200);
    let data: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(data["data"]["messages"][0]["id"], first_id);
    assert_eq!(
        data["data"]["deliveries"][0]["message"],
        data["data"]["messages"][0]
    );
    sqlx::query(
        "UPDATE checklist.messages SET body=repeat('x',1048577),content_source='not-json' WHERE id=$1",
    )
    .bind(first_id)
    .execute(&fixture.pool)
    .await
    .unwrap();
    let (status, body) = fixture.request(&route, "").await;
    assert_eq!(status, 413);
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["error"]["code"],
        "RESULT_TOO_LARGE"
    );
    sqlx::query(
        "UPDATE checklist.messages SET body='carried body',content_source=NULL WHERE id=$1",
    )
    .bind(first_id)
    .execute(&fixture.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.workflow_records(id,project_id,family,revision,details)
         SELECT 'malformed-'||n,$1,'malformed_delivery',1,'{}' FROM generate_series(1,10000) AS n",
    )
    .bind(PROJECT)
    .execute(&fixture.pool)
    .await
    .unwrap();
    let (status, body) = fixture.request(&route, "").await;
    assert_eq!(status, 413);
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["error"]["code"],
        "RESULT_TOO_LARGE"
    );
}

#[tokio::test]
async fn assembled_mcp_keeps_durable_ids_when_json_and_sse_projections_fail() {
    let Some(fixture) = Fixture::start().await else {
        return;
    };
    let token = fixture
        .agent(WORKER, "worker", &["message_send", "project_list"])
        .await;
    fixture
        .agent(REVIEWER, "reviewer", &["session_inbox"])
        .await;
    for (transport, refusal) in [(JSON, "small"), (SSE, "full")] {
        let admission = fixture.service.mint(&token, Audience::Agent).await.unwrap();
        let mut params = json!({"_meta":{
            "io.modelcontextprotocol/protocolVersion":"2026-07-28",
            "checklist/command-admission":admission.proof()
        }});
        params["name"] = json!("message_send");
        params["arguments"] = json!({"project_id":PROJECT,"command_id":admission.command_id.to_string(),
            "recipient":{"kind":"session","session_id":REVIEWER},"body":"One committed message"});
        let body =
            json!({"jsonrpc":"2.0","id":41,"method":"tools/call","params":params}).to_string();
        let request = format!(
            "POST /mcp HTTP/1.1\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\n\
             Accept: {transport}\r\nMcp-Protocol-Version: 2026-07-28\r\nMcp-Method: tools/call\r\n\
             Mcp-Name: message_send\r\nX-Core-Test-Budget: {refusal}"
        );
        let (status, wire) = fixture.request(&request, &body).await;
        assert_eq!(status, 200);
        let wire = wire.strip_prefix("event: message\ndata: ").unwrap_or(&wire);
        let result: Value = serde_json::from_str(wire.trim_end()).unwrap();
        assert_eq!(result["id"], 41);
        let receipt = &result["result"]["structuredContent"];
        assert_eq!(receipt["error"]["code"], "RECEIPT_UNAVAILABLE");
        assert_eq!(
            receipt["command_id"],
            json!(admission.command_id.to_string())
        );
        let args = json!({"project_id":PROJECT,"command_id":admission.command_id.to_string()});
        let refused_lookup = fixture
            .call(&token, "command_status", args.clone(), transport, refusal)
            .await;
        assert_eq!(refused_lookup["error"]["code"], "RECEIPT_UNAVAILABLE");
        assert_eq!(
            refused_lookup["command_id"],
            json!(admission.command_id.to_string())
        );
        let recovered = fixture.call(&token, "command_status", args, JSON, "").await;
        assert_eq!(
            recovered["command_id"],
            json!(admission.command_id.to_string())
        );
        assert_eq!(recovered["command_outcome"], "succeeded");
        sqlx::query("UPDATE checklist.commands SET state='expired',result=NULL,payload_id=NULL WHERE command_id=$1")
            .bind(admission.command_id.to_string()).execute(&fixture.pool).await.unwrap();
        let expired = fixture
            .call(
                &token,
                "command_status",
                json!({"project_id":PROJECT,"command_id":admission.command_id.to_string()}),
                transport,
                refusal,
            )
            .await;
        assert_eq!(expired["error"]["code"], "COMMAND_RESULT_EXPIRED");
    }
}

#[tokio::test]
async fn assembled_policy_and_session_methods_dispatch_and_enforce_scope() {
    let Some(fixture) = Fixture::start().await else {
        return;
    };
    let token = fixture
        .agent(
            WORKER,
            "worker",
            &[
                "policy_preview",
                "policy_propose",
                "policy_apply",
                "policy_acknowledge",
                "session_list",
                "session_update",
            ],
        )
        .await;
    let reviewer = fixture
        .agent(
            REVIEWER,
            "reviewer",
            &[
                "policy_preview",
                "policy_propose",
                "policy_apply",
                "policy_acknowledge",
                "session_list",
                "session_update",
            ],
        )
        .await;
    let args =
        json!({"project_id":PROJECT,"policy":{"required_gates":["review","human_approval"]}});
    let preview = fixture
        .call(&token, "policy_preview", args.clone(), JSON, "")
        .await;
    assert!(preview["digest"].is_string(), "{preview}");
    let (status, reply) = fixture.request(
        &format!("POST /v1/commands/policy_preview HTTP/1.1\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json"),
        &args.to_string(),
    ).await;
    assert_eq!(status, 200, "{reply}");
    let denied = fixture
        .call(&reviewer, "policy_preview", args.clone(), JSON, "")
        .await;
    assert_eq!(denied["error"]["code"], "FORBIDDEN");
    let denied = fixture
        .call(&reviewer, "policy_apply", args, JSON, "")
        .await;
    assert_eq!(denied["error"]["code"], "FORBIDDEN");

    let write = |method: &'static str, args: Value| {
        let fixture = &fixture;
        let token = &token;
        async move {
            let admission = fixture.service.mint(token, Audience::Agent).await.unwrap();
            let mut args = args;
            args["project_id"] = json!(PROJECT);
            args["command_id"] = json!(admission.command_id.to_string());
            let (status, reply) = fixture
                .request(
                    &format!(
                        "POST /v1/commands/{method} HTTP/1.1\r\nAuthorization: Bearer {token}\r\n\
                 Content-Type: application/json\r\nChecklist-Command-Admission: {}",
                        admission.proof()
                    ),
                    &args.to_string(),
                )
                .await;
            (status, serde_json::from_str::<Value>(&reply).unwrap())
        }
    };
    let (status, proposal) = write("policy_propose", json!({"policy":preview["policy"]})).await;
    assert_eq!(status, 200, "{proposal}");
    let (status, applied) = write("policy_apply", json!({"proposal_id":proposal["data"]["id"],
        "digest":proposal["data"]["digest"],"expected_revision":1,"reason":"Require human approval"})).await;
    assert_eq!(status, 200, "{applied}");
    assert_eq!(applied["data"]["policy_revision"], 2);
    let (status, ack) = write(
        "policy_acknowledge",
        json!({"attempt_id":"unowned-attempt",
        "claim_token":"1".repeat(64),"reason":"Cannot acknowledge another claim"}),
    )
    .await;
    assert_eq!(status, 409);
    assert_eq!(ack["error"]["code"], "STALE_CLAIM");

    let claim_token = "1".repeat(64);
    let verifier = hmac(claim_token.as_bytes(), b"checklist.work.claim.v1");
    let mut db = fixture.pool.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
        VALUES($1,'fixture-active',1,'Active','active',0)",
    )
    .bind(PROJECT)
    .execute(&mut *db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.epics(project_id,id,key,revision,name)
        VALUES($1,'fixture-epic','CORE-E1',1,'Fixture epic')",
    )
    .bind(PROJECT)
    .execute(&mut *db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,kind,readiness)
        VALUES($1,'fixture-ticket','CORE-1',1,'fixture-epic','fixture-active','Fixture ticket','work','ready')")
        .bind(PROJECT).execute(&mut *db).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.attempts(project_id,id,revision,task_id,session_id,principal,phase,state,
            authorization_generation,token_verifier,token_epoch,policy_revision,authority_incarnation,authority_epoch,details)
         VALUES($1,'fixture-attempt',4,'fixture-ticket',$2,$2,'implementation','active',1,$3,1,1,$4,1,$5)",
    ).bind(PROJECT).bind(WORKER).bind(verifier.as_bytes()).bind(fixture.identity.incarnation)
      .bind(json!({
        "workspace_id":"core-a-worker-workspace","workspace_revision":1,
        "installation":"synthetic-installation","execution_domain":"core-a-worker-workspace",
        "pending_policy_revision":2,"pending_policy_snapshot":applied["data"]["policy"],
        "pending_policy_checkpoint_revision":3,"pending_policy_checkpoint":"earlier-checkpoint",
        "last_checkpoint":"fresh-checkpoint"
      })).execute(&mut *db).await.unwrap();
    sqlx::query("UPDATE checklist.tickets SET active_attempt_id='fixture-attempt' WHERE project_id=$1 AND id='fixture-ticket'")
        .bind(PROJECT).execute(&mut *db).await.unwrap();
    db.commit().await.unwrap();
    let acknowledgment = json!({
        "attempt_id":"fixture-attempt","claim_token":claim_token,"reason":"New checkpoint saved",
    });
    let (status, premature) = write("policy_acknowledge", acknowledgment.clone()).await;
    assert_eq!(status, 409, "{premature}");
    assert_eq!(premature["error"]["code"], "CHECKPOINT_REQUIRED");
    sqlx::query(
        "INSERT INTO checklist.workflow_records(id,project_id,task_id,family,revision,parent_id,actor,created_at,details)
         VALUES('fixture-checkpoint',$1,'fixture-ticket','checkpoint',1,'fixture-attempt',$2,now(),'{}')",
    ).bind(PROJECT).bind(WORKER).execute(&fixture.pool).await.unwrap();
    let (status, acknowledged) = write("policy_acknowledge", acknowledgment).await;
    assert_eq!(status, 200, "{acknowledged}");
    assert_eq!(acknowledged["data"]["attempt"]["policy_revision"], 2);
    let sessions = fixture
        .call(
            &token,
            "session_list",
            json!({"project_id":PROJECT}),
            JSON,
            "",
        )
        .await;
    assert_eq!(sessions["sessions"].as_array().unwrap().len(), 2);
    let (status, updated) = write(
        "session_update",
        json!({"expected_revision":1,"observation":{"progress":"ready"}}),
    )
    .await;
    assert_eq!(status, 200, "{updated}");
    assert_eq!(updated["data"]["id"], WORKER);
    assert_eq!(updated["data"]["revision"], 2);
    let (status, refused) = write(
        "session_update",
        json!({"expected_revision":2,"state":"ended"}),
    )
    .await;
    assert_eq!(status, 403, "{refused}");
}
