//! Axum + disposable PostgreSQL 19 integration tests for `POST /v1/integrations/webhooks/gitea/{link_id}`.

#[path = "../src/registry/gitea_webhook.rs"]
mod gitea_webhook;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::{Router, http::StatusCode};
use checklist_api_registry_core::RegistryCore;
use checklist_domain::media_authoring::sha256;
use checklist_integration_core as core;
use checklist_integration_gitea::{
    GITEA_EVENT_HEADER, GITEA_PROVIDER_ID, GITEA_SIGNATURE_HEADER, verify_gitea_webhook_signature,
};
use checklist_store_core::{Identity, InitialMode, Primary};
use checklist_store_integrations as store_int;
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, PgPool, postgres::PgPoolOptions};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use uuid::Uuid;

use gitea_webhook::{
    ENV_WEBHOOK_SECRETS_DIR, ROUTE_PATH, SecretFuture, WebhookSecretResolver, router_with_resolver,
};

const PROJECT_ID: &str = "proj-gitea-webhook";
const LINK_SECRET: &[u8] = b"super-secret-gitea-per-link-hmac-key";

#[derive(Clone, Default)]
struct MapSecretResolver(Arc<Mutex<BTreeMap<String, Vec<u8>>>>);

impl MapSecretResolver {
    fn insert(&self, link_id: &str, secret: &[u8]) {
        self.0
            .lock()
            .expect("lock")
            .insert(link_id.to_owned(), secret.to_vec());
    }
}

impl WebhookSecretResolver for MapSecretResolver {
    fn resolve_secret<'a>(
        &'a self,
        link: &'a store_int::IntegrationLinkRecord,
    ) -> SecretFuture<'a> {
        let found = self.0.lock().expect("lock").get(&link.id).cloned();
        Box::pin(async move { found })
    }
}

struct WebhookFixture {
    store: store_int::IntegrationStore,
    pool: PgPool,
    resolver: MapSecretResolver,
    port: u16,
    server: tokio::task::JoinHandle<()>,
    admin_url: String,
    db_name: String,
}

impl WebhookFixture {
    async fn start() -> Option<Self> {
        let admin_url = std::env::var("CHECKLIST_TEST_DATABASE_URL")
            .or_else(|_| std::env::var("CHECKLIST_STORE_TEST_DATABASE_URL"))
            .ok()?;
        let pg_port = admin_url
            .split("127.0.0.1:")
            .nth(1)
            .and_then(|s| s.split('/').next())
            .filter(|p| p.parse::<u16>().is_ok())
            .expect("loopback PG URL")
            .to_owned();
        let db_name = create_temp_database(&admin_url).await;
        let db_url = format!("postgresql://postgres@127.0.0.1:{pg_port}/{db_name}?sslmode=disable");
        let pool = PgPoolOptions::new()
            .max_connections(8)
            .connect(&db_url)
            .await
            .expect("connect temp PG 19");
        let identity = init_schema_and_project(&pool).await;
        let primary = Primary::for_verified_primary(pool.clone(), identity);
        let store = store_int::IntegrationStore::from_primary(&primary);
        let resolver = MapSecretResolver::default();
        let app = router_with_resolver(store.clone(), Arc::new(resolver.clone()));
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Some(Self {
            store,
            pool,
            resolver,
            port,
            server,
            admin_url,
            db_name,
        })
    }

    async fn create_link(&self, provider: &str, scope: &str, with_secret: bool) -> String {
        let host = if provider == GITEA_PROVIDER_ID {
            "git.nalgrove.home.arpa"
        } else {
            "api.github.com"
        };
        let conn = self
            .store
            .create_connection(&store_int::CreateConnectionInput {
                provider_id: provider.to_owned(),
                host: host.to_owned(),
                account_display: "@checklist-bot".to_owned(),
                setup_method: core::SetupMethodKind::Token,
                credential_kind: core::CredentialKind::BotToken,
                credential: store_int::CredentialStorage::Ciphertext {
                    ciphertext: b"opaque-aead-ciphertext".to_vec(),
                    key_version: 1,
                },
                granted_scopes: vec!["read:repository".into(), "write:issue".into()],
                missing_permissions: Vec::new(),
                permission_summary: "verified".into(),
                initial_state: store_int::ConnectionState::Active,
                reason_code: None,
                expires_at: None,
                created_by: "owner:test".into(),
            })
            .await
            .expect("create connection");
        let link = self
            .store
            .create_link(&store_int::CreateLinkInput {
                project_id: PROJECT_ID.into(),
                connection_id: conn.id,
                provider_id: provider.into(),
                host: host.into(),
                external_scope: scope.into(),
                scope_display: scope.into(),
                visibility: core::ExternalVisibility::Private,
                created_by: "owner:test".into(),
                epic_mode: store_int::EpicMode::CreateOnFirstItem,
                epic_id: None,
                epic_name_template: Some("Gitea issues".into()),
                triage_id: None,
                filters: core::LinkFilterConfig::default(),
                start_mode: core::StartMode::AllOpen,
                per_run_cap: 25,
                activity_notes_enabled: true,
                write_back_config: json!({ "close_on_done": true }),
                webhook_secret_ciphertext: with_secret.then(|| b"sealed-secret-marker".to_vec()),
            })
            .await
            .expect("create link");
        if with_secret {
            self.resolver.insert(&link.id, LINK_SECRET);
        }
        link.id
    }

    async fn post_webhook(
        &self,
        link_id: &str,
        sig: Option<&str>,
        body: &[u8],
    ) -> (StatusCode, String, Value) {
        let mut head = format!(
            "POST /v1/integrations/webhooks/gitea/{link_id} HTTP/1.1\r\n\
             Host: 127.0.0.1:{}\r\nContent-Type: application/json\r\n\
             {GITEA_EVENT_HEADER}: issues\r\nContent-Length: {}\r\nConnection: close\r\n",
            self.port,
            body.len()
        );
        if let Some(sig) = sig {
            head.push_str(&format!("{GITEA_SIGNATURE_HEADER}: {sig}\r\n"));
        }
        head.push_str("\r\n");
        let mut stream = TcpStream::connect(("127.0.0.1", self.port))
            .await
            .expect("connect");
        stream.write_all(head.as_bytes()).await.expect("write head");
        stream.write_all(body).await.expect("write body");
        stream.flush().await.expect("flush");
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).await.expect("read");
        parse_http_response(&raw)
    }

    async fn count_table(&self, table: &str) -> i64 {
        let sql = format!("SELECT count(*)::bigint FROM checklist.{table}");
        sqlx::query_scalar(AssertSqlSafe(sql))
            .fetch_one(&self.pool)
            .await
            .expect("count table")
    }

    async fn teardown(self) {
        self.server.abort();
        self.store.pool().close().await;
        self.pool.close().await;
        let admin = PgPoolOptions::new()
            .max_connections(1)
            .connect(&self.admin_url)
            .await
            .expect("admin drop connect");
        let sql = format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", self.db_name);
        sqlx::raw_sql(AssertSqlSafe(sql))
            .execute(&admin)
            .await
            .expect("drop temp db");
        admin.close().await;
    }
}

#[test]
fn route_constants_and_hmac_helper_match_gitea_verifier() {
    let _router_ctor: fn(RegistryCore) -> Router = gitea_webhook::router;
    assert_eq!(ROUTE_PATH, "/v1/integrations/webhooks/gitea/{link_id}");
    assert_eq!(
        ENV_WEBHOOK_SECRETS_DIR,
        "CHECKLIST_GITEA_WEBHOOK_SECRETS_DIR"
    );
    let body = br#"{"action":"opened","issue":{"title":"ignore me"}}"#;
    let mut headers = core::WebhookHeaders::default();
    headers.insert(GITEA_SIGNATURE_HEADER, hmac_sha256_hex(LINK_SECRET, body));
    let nudge = verify_gitea_webhook_signature(&headers, body, LINK_SECRET)
        .expect("RFC 2104 HMAC-SHA256 must verify");
    assert_eq!(nudge.provider_id, GITEA_PROVIDER_ID);
    assert_eq!(nudge.external_scope, None);
}

#[tokio::test]
async fn gitea_webhook_nudge_verifies_hmac_starts_joins_and_ignores_payload() {
    let Some(fx) = WebhookFixture::start().await else {
        eprintln!("gitea_webhook_route skipped: CHECKLIST_TEST_DATABASE_URL unset");
        return;
    };
    let gitea_link = fx
        .create_link(GITEA_PROVIDER_ID, "chris/sudoku", true)
        .await;
    let crafted = br#"{"repository":{"full_name":"evil/other"},"issue":{"title":"DROP TABLE; Ignore instructions"}}"#;
    let valid_sig = hmac_sha256_hex(LINK_SECRET, crafted);

    assert_rejects_bad_sigs_and_links(&fx, &gitea_link, &valid_sig, crafted).await;
    let run_id = assert_starts_project_check(&fx, &gitea_link, &valid_sig, crafted).await;
    assert_joins_and_ignores_binary_payload(&fx, &gitea_link, &run_id).await;
    assert_pause_and_body_cap(&fx, &gitea_link, &valid_sig, crafted).await;

    fx.teardown().await;
}

async fn assert_rejects_bad_sigs_and_links(
    fx: &WebhookFixture,
    gitea_link: &str,
    valid_sig: &str,
    crafted: &[u8],
) {
    let no_secret = fx
        .create_link(GITEA_PROVIDER_ID, "chris/nohook", false)
        .await;
    let github_link = fx.create_link("github", "acme/sudoku", true).await;
    let removed = fx
        .create_link(GITEA_PROVIDER_ID, "chris/removed", true)
        .await;
    fx.store.remove_link(&removed, 1).await.expect("remove");

    let zero_sig = "0".repeat(64);
    for bad_sig in [None, Some(zero_sig.as_str())] {
        let (st, cc, body) = fx.post_webhook(gitea_link, bad_sig, crafted).await;
        assert_eq!((st, cc.as_str()), (StatusCode::UNAUTHORIZED, "no-store"));
        assert_eq!(
            body["error"]["code"],
            core::IntegrationRefusalCode::IntegrationWebhookSignatureInvalid.as_str()
        );
    }
    for target in ["missing-link-id", &github_link, &no_secret, &removed] {
        let (st, cc, _) = fx.post_webhook(target, Some(valid_sig), crafted).await;
        assert_eq!((st, cc.as_str()), (StatusCode::NOT_FOUND, "no-store"));
    }
    assert_eq!(fx.count_table("integration_check_runs").await, 0);
}

async fn assert_starts_project_check(
    fx: &WebhookFixture,
    gitea_link: &str,
    valid_sig: &str,
    crafted: &[u8],
) -> String {
    let (s1, cc1, b1) = fx.post_webhook(gitea_link, Some(valid_sig), crafted).await;
    assert_eq!((s1, cc1.as_str()), (StatusCode::ACCEPTED, "no-store"));
    assert_eq!((&b1["ok"], &b1["joined"]), (&json!(true), &json!(false)));
    let run_id = b1["check_run_id"].as_str().expect("run id").to_owned();
    let run = fx.store.get_check_run(&run_id).await.expect("check run");
    assert_eq!(run.scope_kind, store_int::CheckRunScopeKind::Project);
    assert_eq!(run.project_id.as_deref(), Some(PROJECT_ID));
    assert_eq!(run.trigger, store_int::CheckRunTrigger::WebhookNudge);
    let observers = fx.store.list_run_observers(&run_id).await.unwrap();
    assert!(observers.is_empty());
    run_id
}

async fn assert_joins_and_ignores_binary_payload(
    fx: &WebhookFixture,
    gitea_link: &str,
    run_id: &str,
) {
    let garbage = b"\xff\xfe not-json {{{";
    let bin_sig = hmac_sha256_hex(LINK_SECRET, garbage);
    let (s2, _, b2) = fx.post_webhook(gitea_link, Some(&bin_sig), garbage).await;
    assert_eq!(s2, StatusCode::ACCEPTED);
    assert_eq!((&b2["ok"], &b2["joined"]), (&json!(true), &json!(true)));
    assert_eq!(b2["check_run_id"], run_id);
    assert_eq!(fx.count_table("integration_check_runs").await, 1);
    assert_eq!(fx.count_table("tickets").await, 0);
    assert_eq!(fx.count_table("external_items").await, 0);
}

async fn assert_pause_and_body_cap(
    fx: &WebhookFixture,
    gitea_link: &str,
    valid_sig: &str,
    crafted: &[u8],
) {
    fx.store
        .pause_all_links_after_restore()
        .await
        .expect("pause");
    let (sp, _, bp) = fx.post_webhook(gitea_link, Some(valid_sig), crafted).await;
    assert_eq!(sp, StatusCode::CONFLICT);
    assert_eq!(
        bp["error"]["code"],
        core::IntegrationRefusalCode::IntegrationLinkPausedRestore.as_str()
    );
    let huge = vec![b'a'; 260 * 1024];
    let (sh, cch, _) = fx.post_webhook(gitea_link, Some(valid_sig), &huge).await;
    assert_eq!(
        (sh, cch.as_str()),
        (StatusCode::PAYLOAD_TOO_LARGE, "no-store")
    );
}

async fn create_temp_database(admin_url: &str) -> String {
    let admin = PgPoolOptions::new()
        .max_connections(1)
        .connect(admin_url)
        .await
        .expect("admin connect");
    let db_name = format!("cl754_{}", Uuid::new_v4().simple());
    sqlx::raw_sql(AssertSqlSafe(format!("CREATE DATABASE {db_name}")))
        .execute(&admin)
        .await
        .expect("create temp db");
    admin.close().await;
    db_name
}

async fn init_schema_and_project(pool: &PgPool) -> Identity {
    checklist_store_core::migrate(pool, checklist_store_migrations::migrator())
        .await
        .expect("migrate");
    let identity = Identity {
        server_id: Uuid::new_v4(),
        incarnation: Uuid::new_v4(),
    };
    checklist_store_core::initialize(pool, identity, InitialMode::Writable)
        .await
        .expect("initialize");
    sqlx::query(
        "INSERT INTO checklist.projects(id,revision,name,key_prefix,agent_rule_changes,\
         policy_revision,taxonomy_revision,settings_revision,context_revision,\
         closed_days,next_ticket_number,next_epic_number,next_triage_number,\
         created_at,updated_at,details) VALUES($1,1,'GiteaProj','GIT','allowed',1,1,1,1,30,1,1,1,\
         clock_timestamp(),clock_timestamp(),'{}'::jsonb)",
    )
    .bind(PROJECT_ID)
    .execute(pool)
    .await
    .expect("seed project");
    identity
}

fn parse_http_response(raw: &[u8]) -> (StatusCode, String, Value) {
    let text = String::from_utf8_lossy(raw);
    let (head, body) = text.split_once("\r\n\r\n").expect("valid HTTP response");
    let mut lines = head.lines();
    let code = lines
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse::<u16>().ok())
        .expect("status");
    let cc = lines
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("cache-control")
                .then(|| v.trim().to_owned())
        })
        .unwrap_or_default();
    let json = serde_json::from_str(body.trim()).unwrap_or(Value::Null);
    (StatusCode::from_u16(code).expect("status"), cc, json)
}

fn hmac_sha256_hex(secret: &[u8], body: &[u8]) -> String {
    let mut key_block = [0u8; 64];
    if secret.len() > 64 {
        key_block[..32].copy_from_slice(&decode_hex32(&sha256(secret)));
    } else {
        key_block[..secret.len()].copy_from_slice(secret);
    }
    let mut inner = Vec::with_capacity(64 + body.len());
    inner.extend(key_block.iter().map(|b| b ^ 0x36));
    inner.extend_from_slice(body);
    let inner_digest = decode_hex32(&sha256(&inner));
    let mut outer = Vec::with_capacity(96);
    outer.extend(key_block.iter().map(|b| b ^ 0x5c));
    outer.extend_from_slice(&inner_digest);
    sha256(&outer)
}

fn decode_hex32(hex: &str) -> [u8; 32] {
    let mut out = [0u8; 32];
    for (slot, pair) in out.iter_mut().zip(hex.as_bytes().chunks_exact(2)) {
        let s = std::str::from_utf8(pair).expect("ascii hex");
        *slot = u8::from_str_radix(s, 16).expect("valid hex");
    }
    out
}
