//! Axum + disposable PostgreSQL 19 integration tests for `POST /v1/integrations/webhooks/gitea/{link_id}`.

#[path = "../src/registry/gitea_webhook.rs"]
mod gitea_webhook;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::{
    extract::Request,
    http::StatusCode,
    middleware::{self, Next},
    response::{IntoResponse as _, Response},
};
use checklist_api::base::framing::{BudgetedOutput, FrameBudget};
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
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::{TcpListener, TcpStream},
};
use uuid::Uuid;

use gitea_webhook::{
    ENV_WEBHOOK_SECRETS_DIR, ROUTE_PATH, SecretFuture, WebhookSecretResolver, router_with_resolver,
};

const PROJECT_ID: &str = "proj-gitea-webhook";
const LINK_SECRET: &[u8] = b"super-secret-gitea-per-link-hmac-key";

#[derive(Clone, Default)]
struct MapSecretResolver(Arc<Mutex<BTreeMap<String, Vec<u8>>>>);

impl WebhookSecretResolver for MapSecretResolver {
    fn resolve_secret<'a>(&'a self, link: &'a store_int::IntegrationLinkRecord) -> SecretFuture<'a> {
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
        let pg_port = admin_url.split("127.0.0.1:").nth(1)
            .and_then(|s| s.split('/').next())
            .filter(|p| p.parse::<u16>().is_ok())
            .expect("loopback PG URL")
            .to_owned();
        let db_name = create_temp_database(&admin_url).await;
        let db_url = format!("postgresql://postgres@127.0.0.1:{pg_port}/{db_name}?sslmode=disable");
        let pool = PgPoolOptions::new().max_connections(8).connect(&db_url).await.expect("connect temp PG 19");
        let primary = Primary::for_verified_primary(pool.clone(), init_schema_and_project(&pool).await);
        let (store, resolver) = (store_int::IntegrationStore::from_primary(&primary), MapSecretResolver::default());
        let app = router_with_resolver(store.clone(), Arc::new(resolver.clone()))
            .layer(middleware::from_fn(budget_ingress_check));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move { let _ = axum::serve(listener, app).await; });
        Some(Self { store, pool,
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
        let conn_id = seed_connection(&self.store, provider, host).await;
        let secret_ct = with_secret.then(|| b"sealed-secret-marker".to_vec());
        let link = self
            .store
            .create_link(&store_int::CreateLinkInput {
                project_id: PROJECT_ID.into(),
                connection_id: conn_id,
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
                webhook_secret_ciphertext: secret_ct,
            })
            .await
            .unwrap();
        if with_secret {
            self.resolver
                .0
                .lock()
                .unwrap()
                .insert(link.id.clone(), LINK_SECRET.into());
        }
        link.id
    }

    async fn post_webhook(
        &self,
        link_id: &str,
        sig: Option<&str>,
        body: &[u8],
    ) -> (StatusCode, String, Value) {
        let sig_line = sig
            .map(|s| format!("{GITEA_SIGNATURE_HEADER}: {s}\r\n"))
            .unwrap_or_default();
        let head = format!(
            "POST /v1/integrations/webhooks/gitea/{link_id} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\
             Content-Type: application/json\r\n{GITEA_EVENT_HEADER}: issues\r\n\
             Content-Length: {}\r\nConnection: close\r\n{sig_line}\r\n",
            self.port,
            body.len()
        );
        let mut s = TcpStream::connect(("127.0.0.1", self.port)).await.unwrap();
        s.write_all(head.as_bytes()).await.unwrap();
        s.write_all(body).await.unwrap();
        s.flush().await.unwrap();
        let mut raw = Vec::new();
        s.read_to_end(&mut raw).await.unwrap();
        parse_http_response(&raw)
    }

    async fn count_table(&self, table: &str) -> i64 {
        let sql = AssertSqlSafe(format!("SELECT count(*)::bigint FROM checklist.{table}"));
        sqlx::query_scalar(sql).fetch_one(&self.pool).await.unwrap()
    }

    async fn teardown(self) {
        self.server.abort();
        self.store.pool().close().await;
        self.pool.close().await;
        let admin = PgPoolOptions::new()
            .max_connections(1)
            .connect(&self.admin_url)
            .await
            .unwrap();
        let sql = AssertSqlSafe(format!(
            "DROP DATABASE IF EXISTS {} WITH (FORCE)",
            self.db_name
        ));
        sqlx::raw_sql(sql).execute(&admin).await.unwrap();
        admin.close().await;
    }
}

async fn seed_connection(
    store: &store_int::IntegrationStore,
    provider: &str,
    host: &str,
) -> String {
    store
        .create_connection(&store_int::CreateConnectionInput {
            provider_id: provider.into(),
            host: host.into(),
            account_display: "@checklist-bot".into(),
            setup_method: core::SetupMethodKind::Token,
            credential_kind: core::CredentialKind::BotToken,
            credential: store_int::CredentialStorage::Ciphertext {
                ciphertext: b"opaque-aead-ciphertext".into(),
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
        .unwrap()
        .id
}

#[test]
fn route_constants_and_hmac_helper_match_gitea_verifier() {
    let _router_ctor: fn(RegistryCore) -> axum::Router = gitea_webhook::router;
    assert_eq!(ROUTE_PATH, "/v1/integrations/webhooks/gitea/{link_id}");
    assert_eq!(
        ENV_WEBHOOK_SECRETS_DIR,
        "CHECKLIST_GITEA_WEBHOOK_SECRETS_DIR"
    );
    let body = br#"{"action":"opened","issue":{"title":"ignore me"}}"#;
    let mut headers = core::WebhookHeaders::default();
    headers.insert(GITEA_SIGNATURE_HEADER, hmac_sha256_hex(LINK_SECRET, body));
    let nudge = verify_gitea_webhook_signature(&headers, body, LINK_SECRET).expect("HMAC verifies");
    assert_eq!(
        (nudge.provider_id.as_str(), nudge.external_scope),
        (GITEA_PROVIDER_ID, None)
    );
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

async fn assert_bad_signatures(fx: &WebhookFixture, link_id: &str, body: &[u8]) {
    let zero_sig = "0".repeat(64);
    let expected = core::IntegrationRefusalCode::IntegrationWebhookSignatureInvalid.as_str();
    for bad_sig in [None, Some(zero_sig.as_str())] {
        let (st, cc, json_body) = fx.post_webhook(link_id, bad_sig, body).await;
        assert_eq!((st, cc.as_str()), (StatusCode::UNAUTHORIZED, "no-store"));
        assert_eq!(json_body["error"]["code"], expected);
    }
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

    assert_bad_signatures(fx, gitea_link, crafted).await;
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
    assert!(
        fx.store
            .list_run_observers(&run_id)
            .await
            .unwrap()
            .is_empty()
    );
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
    assert_eq!(
        (&b2["ok"], &b2["joined"], &b2["check_run_id"]),
        (&json!(true), &json!(true), &json!(run_id))
    );
    assert_eq!(fx.count_table("integration_check_runs").await, 1);
    assert_eq!(fx.count_table("tickets").await, 0);
    assert_eq!(fx.count_table("external_items").await, 0);
}

async fn budget_ingress_check(mut request: Request, next: Next) -> Response {
    request.extensions_mut().insert(FrameBudget::default());
    let mut resp = next.run(request).await;
    if resp.extensions_mut().remove::<BudgetedOutput>().is_none() {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    let nosniff = resp.headers().get("x-content-type-options");
    assert_eq!(nosniff.and_then(|v| v.to_str().ok()), Some("nosniff"));
    resp
}

async fn assert_pause_and_body_cap(
    fx: &WebhookFixture,
    link_id: &str,
    valid_sig: &str,
    crafted: &[u8],
) {
    fx.store.pause_all_links_after_restore().await.unwrap();
    assert_bad_signatures(fx, link_id, crafted).await;
    let (sp, _, bp) = fx.post_webhook(link_id, Some(valid_sig), crafted).await;
    let paused = core::IntegrationRefusalCode::IntegrationLinkPausedRestore.as_str();
    assert_eq!(
        (sp, bp["error"]["code"].as_str()),
        (StatusCode::CONFLICT, Some(paused))
    );
    let huge = vec![b'a'; 260 * 1024];
    let (sh, cch, _) = fx.post_webhook(link_id, Some(valid_sig), &huge).await;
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
        .unwrap();
    let db_name = format!("cl754_{}", Uuid::new_v4().simple());
    sqlx::raw_sql(AssertSqlSafe(format!("CREATE DATABASE {db_name}")))
        .execute(&admin)
        .await
        .unwrap();
    admin.close().await;
    db_name
}

async fn init_schema_and_project(pool: &PgPool) -> Identity {
    let migrator = checklist_store_migrations::migrator();
    checklist_store_core::migrate(pool, migrator).await.unwrap();
    let id = Identity {
        server_id: Uuid::new_v4(),
        incarnation: Uuid::new_v4(),
    };
    checklist_store_core::initialize(pool, id, InitialMode::Writable)
        .await
        .unwrap();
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
    .unwrap();
    id
}

fn parse_http_response(raw: &[u8]) -> (StatusCode, String, Value) {
    let text = String::from_utf8_lossy(raw);
    let (head, body) = text.split_once("\r\n\r\n").expect("valid HTTP response");
    let mut lines = head.lines();
    let status = lines
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .unwrap();
    let code = StatusCode::from_u16(status.parse().unwrap()).unwrap();
    let cc = lines
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("cache-control")
                .then(|| v.trim().to_owned())
        })
        .unwrap_or_default();
    (
        code,
        cc,
        serde_json::from_str(body.trim()).unwrap_or(Value::Null),
    )
}

fn hmac_sha256_hex(secret: &[u8], body: &[u8]) -> String {
    assert!(secret.len() <= 64);
    let mut key_block = [0u8; 64];
    key_block[..secret.len()].copy_from_slice(secret);
    let mut inner: Vec<u8> = key_block.iter().map(|b| b ^ 0x36).collect();
    inner.extend_from_slice(body);
    let mut outer: Vec<u8> = key_block.iter().map(|b| b ^ 0x5c).collect();
    for pair in sha256(&inner).as_bytes().chunks_exact(2) {
        outer.push(u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap());
    }
    sha256(&outer)
}
