use super::{Config, Registry};
use axum::{
    extract::Request,
    http::{Extensions, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use checklist_domain::identity::{Audience, Digest, Origin, encode_secret};
use checklist_store_admission::proof::AdmissionKey;
use checklist_store_core::{Identity, InitialMode};
use checklist_store_runtime::{Store, identity::IdentityService};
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
    LazyLock::new(|| Arc::new(Semaphore::new(32 * 1024 * 1024)));

#[derive(Clone, Copy)]
struct RefuseOutput(StatusCode);

#[derive(Clone, Copy)]
struct RefuseQuery;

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
        Self::start_with(false).await
    }

    async fn start_with(public_mcp: bool) -> Option<Self> {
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
        let (service, registry) = Self::registry(&pool, store);
        let (port, server) = Self::serve(registry, public_mcp).await;
        Self::seed_project(&pool).await;
        Some(Self {
            pool,
            service,
            identity,
            port,
            server,
        })
    }

    fn registry(pool: &PgPool, store: Arc<Store>) -> (Arc<IdentityService>, Registry) {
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
                if ext.get::<RefuseOutput>().is_some() || ext.get::<RefuseQuery>().is_some() {
                    return None;
                }
                OUTPUT
                    .clone()
                    .try_acquire_many_owned(bytes.try_into().ok()?)
                    .ok()
            },
        );
        (service, registry)
    }

    async fn serve(registry: Registry, public_mcp: bool) -> (u16, tokio::task::JoinHandle<()>) {
        let routers = registry.routers();
        let mcp = if public_mcp {
            registry.protect_mcp(routers.mcp)
        } else {
            routers.mcp
        };
        let app = routers
            .ordinary
            .merge(routers.streams)
            .merge(mcp)
            .layer(middleware::from_fn(fixture_budget));
        let app = if public_mcp {
            app.layer(middleware::from_fn(fixture_allowlist))
        } else {
            app
        };
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (port, server)
    }

    async fn seed_project(pool: &PgPool) {
        sqlx::query(
            "INSERT INTO checklist.projects(id,revision,name,key_prefix,agent_rule_changes,
                policy_revision,taxonomy_revision,settings_revision,context_revision,closed_days,
                next_ticket_number,next_epic_number,next_triage_number)
             VALUES ($1,1,'Core A fixture','CORE','allowed',1,1,1,1,30,1,1,1)",
        )
        .bind(PROJECT)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO checklist.project_removal_fences(project_id) VALUES ($1)")
            .bind(PROJECT)
            .execute(pool)
            .await
            .unwrap();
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
        Self::seed_agent(&mut tx, id, &machine, &workspace, &caps, binding).await;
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

    async fn seed_agent(
        tx: &mut sqlx::PgConnection,
        id: &str,
        machine: &str,
        workspace: &str,
        caps: &Value,
        binding: Value,
    ) {
        let digest = Digest::hash(b"synthetic root");
        sqlx::query(
            "INSERT INTO checklist.issuer_bindings (id,principal,kind,generation,created_at)
             VALUES ($1,$1,'machine',1,statement_timestamp()),($2,$2,'agent_session',1,statement_timestamp())",
        ).bind(machine).bind(id).execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO checklist.identity_machines(issuer_id,providers) VALUES ($1,'[\"codex\"]')")
            .bind(machine).execute(&mut *tx).await.unwrap();
        sqlx::query(
            "INSERT INTO checklist.workspace_grants(id,project_id,machine_id,revision,root_ref,root_fingerprint,binding_scope,permission)
             VALUES ($1,$2,$3,1,'synthetic-root',$4,$1,'write')",
        ).bind(workspace).bind(PROJECT).bind(machine).bind(digest.as_bytes())
         .execute(&mut *tx).await.unwrap();
        sqlx::query("INSERT INTO checklist.identity_workspace_capabilities(workspace_id,capabilities) VALUES ($1,$2)")
            .bind(workspace).bind(caps).execute(&mut *tx).await.unwrap();
        sqlx::query(
            "INSERT INTO checklist.project_grants(project_id,issuer_id,generation,workspace_id,capabilities)
             VALUES($1,$2,1,NULL,$5),($1,$3,1,$4,$5)",
        ).bind(PROJECT).bind(machine).bind(id).bind(workspace).bind(caps)
         .execute(&mut *tx).await.unwrap();
        sqlx::query(
            "INSERT INTO checklist.sessions(id,revision,principal,machine_id,provider,
                native_installation,native_conversation_id,authorization_generation,state)
             VALUES($1,1,$1,$2,'codex','synthetic-installation',$1,1,'active')",
        )
        .bind(id)
        .bind(machine)
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO checklist.session_projects(project_id,session_id,workspace_id,generation,status,inbox_ordinal)
             VALUES($1,$2,$3,1,'active',0)",
        ).bind(PROJECT).bind(id).bind(workspace).execute(&mut *tx).await.unwrap();
        sqlx::query(
            "INSERT INTO checklist.identity_broker_sessions(session_id,machine_generation,workspace_id,workspace_revision,machine_grant_generation,attestation)
             VALUES($1,1,$2,1,1,$3)",
        ).bind(id).bind(workspace).bind(binding).execute(&mut *tx).await.unwrap();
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
        self.rpc(
            token,
            "tools/call",
            Some(method),
            args,
            (transport, refusal),
        )
        .await["result"]["structuredContent"]
            .clone()
    }

    async fn rpc(
        &self,
        token: &str,
        method: &str,
        name: Option<&str>,
        args: Value,
        projection: (&str, &str),
    ) -> Value {
        let (transport, refusal) = projection;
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

async fn fixture_budget(mut request: Request, next: Next) -> Response {
    match request
        .headers()
        .get("x-core-test-budget")
        .and_then(|v| v.to_str().ok())
    {
        Some("small") => {
            request
                .extensions_mut()
                .insert(RefuseOutput(StatusCode::PAYLOAD_TOO_LARGE));
        }
        Some("full") => {
            request
                .extensions_mut()
                .insert(RefuseOutput(StatusCode::TOO_MANY_REQUESTS));
        }
        Some("query") => {
            request.extensions_mut().insert(RefuseQuery);
        }
        _ => {}
    }
    next.run(request).await
}

async fn fixture_allowlist(request: Request, next: Next) -> Response {
    if Registry::client_route_allowed(request.method(), request.uri().path()) {
        return next.run(request).await;
    }
    StatusCode::NOT_FOUND.into_response()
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

mod pickup;

#[tokio::test]
async fn assembled_pickup_and_ack_match_live_broker_roles() {
    pickup::run().await;
}

mod inbox;

#[tokio::test]
async fn assembled_inbox_stops_before_the_next_page_after_refusal() {
    inbox::run().await;
}

mod durable;

#[tokio::test]
async fn assembled_mcp_keeps_durable_ids_when_json_and_sse_projections_fail() {
    durable::run().await;
}

mod policy;
mod request_boundary;
mod session_roles;

#[tokio::test]
async fn assembled_policy_and_session_methods_dispatch_and_enforce_scope() {
    policy::run().await;
}

#[tokio::test]
async fn session_roles_require_current_caller_claims() {
    session_roles::run().await;
}
