//! End-to-end DB ciphertext + loopback `EdgeService` Gitea webhook verification (`CL-754`).

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::http::StatusCode;
use checklist_domain::media_authoring::sha256;
use checklist_integration_core as core;
use checklist_integration_edge::{
    BridgeSecret, EdgeClientConfig, EdgeService, EdgeServiceParts, EgressConfig, EgressHttpClient,
    IntegrationEdgeClient, IntegrationKeyRing, ProvisionWebhookSecretRequest, RateLimitScheduler,
    decode_ciphertext_b64,
};
use checklist_integration_gitea::GITEA_PROVIDER_ID;
use checklist_store_core::{Identity, InitialMode};
use checklist_store_integrations as store_int;
use serde_json::Value;
use sqlx::{AssertSqlSafe, PgPool, postgres::PgPoolOptions};
use tokio::net::TcpListener;
use uuid::Uuid;

use super::{
    MapSecretResolver, PROJECT_ID, SecretFuture, WebhookFixture, WebhookSecretResolver,
    assert_bad_signatures, link_input, seed_connection,
};

struct EmptySecretResolver;

impl WebhookSecretResolver for EmptySecretResolver {
    fn resolve_secret<'a>(
        &'a self,
        _link: &'a store_int::IntegrationLinkRecord,
    ) -> SecretFuture<'a> {
        Box::pin(async { None })
    }
}

#[tokio::test]
async fn gitea_webhook_verifies_db_ciphertext_via_edge_without_secrets_dir() {
    let Some((fx, edge_client, edge_task)) = start_edge_webhook_fixture().await else {
        eprintln!("gitea_webhook_route edge test skipped: CHECKLIST_TEST_DATABASE_URL unset");
        return;
    };
    let (link_id, sec1) = seed_edge_webhook_link(&fx, &edge_client).await;
    let body = br#"{"action":"opened"}"#;
    let sig1 = hmac_sha256_hex(sec1.as_bytes(), body);
    let (st, cc, b) = fx.post_webhook(&link_id, Some(&sig1), body).await;
    assert_eq!((st, cc.as_str()), (StatusCode::ACCEPTED, "no-store"));
    assert_eq!(b["ok"], true);
    assert_bad_signatures(&fx, &link_id, body).await;
    assert_rotate_and_disable_via_edge(&fx, &edge_client, &link_id, &sig1, body).await;
    edge_task.abort();
    fx.teardown().await;
}

async fn start_edge_webhook_fixture() -> Option<(
    WebhookFixture,
    Arc<IntegrationEdgeClient>,
    tokio::task::JoinHandle<()>,
)> {
    let (fx, (edge_client, edge_task)) =
        WebhookFixture::start_with(MapSecretResolver::default(), |identity| async move {
            let (client, task) = spawn_loopback_edge(identity).await;
            (
                Arc::new(EmptySecretResolver) as Arc<dyn WebhookSecretResolver>,
                Some(Arc::clone(&client)),
                (client, task),
            )
        })
        .await?;
    Some((fx, edge_client, edge_task))
}

async fn spawn_loopback_edge(
    identity: checklist_store_core::Identity,
) -> (Arc<IntegrationEdgeClient>, tokio::task::JoinHandle<()>) {
    let gitea_source = checklist_integration_gitea::GiteaIssueSource::new().unwrap();
    let registry = Arc::new(
        core::IntegrationProviderRegistry::builder()
            .register_source(Arc::new(gitea_source))
            .unwrap()
            .build(),
    );
    let bridge = BridgeSecret::from_bytes(b"cl933-gitea-webhook-edge-secret!!".to_vec()).unwrap();
    let edge_svc = Arc::new(
        EdgeService::new(EdgeServiceParts {
            server_id: identity.server_id,
            store_incarnation: identity.incarnation,
            key_ring: IntegrationKeyRing::from_single_key(1, [0x77u8; 32]).unwrap(),
            bridge_secret: bridge.clone(),
            registry: Arc::clone(&registry),
            egress: Arc::new(EgressHttpClient::new(EgressConfig::default()).unwrap()),
            rate_limiter: Arc::new(RateLimitScheduler::from_registry(&registry)),
            vault: None,
            app_flow_exchangers: BTreeMap::new(),
            internal_ca_pem: None,
        })
        .unwrap(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, EdgeService::router(edge_svc)).await;
    });
    let client = Arc::new(
        IntegrationEdgeClient::new(EdgeClientConfig::new(
            format!("http://127.0.0.1:{port}"),
            bridge,
        ))
        .unwrap(),
    );
    (client, task)
}

async fn seed_edge_webhook_link(
    fx: &WebhookFixture,
    edge_client: &IntegrationEdgeClient,
) -> (String, String) {
    let conn_id = seed_connection(&fx.store, GITEA_PROVIDER_ID, "git.nalgrove.home.arpa").await;
    let link_id = format!("lnk-{}", Uuid::new_v4().simple());
    let prov = edge_client
        .provision_webhook_secret(&ProvisionWebhookSecretRequest {
            correlation_id: "c1".into(),
            provider_id: GITEA_PROVIDER_ID.into(),
            link_id: link_id.clone(),
        })
        .await
        .unwrap();
    let ct = decode_ciphertext_b64(&prov.webhook_secret_ciphertext_b64).unwrap();
    let mut tx = fx.pool.begin().await.unwrap();
    let inp = link_input(
        GITEA_PROVIDER_ID,
        "git.nalgrove.home.arpa",
        conn_id,
        "chris/edge-webhook",
        Some(ct),
    );
    store_int::create_link_with_id(&mut tx, &link_id, &inp)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    (link_id, prov.webhook_secret.clone())
}

async fn assert_rotate_and_disable_via_edge(
    fx: &WebhookFixture,
    edge_client: &IntegrationEdgeClient,
    link_id: &str,
    sig1: &str,
    body: &[u8],
) {
    let prov2 = edge_client
        .provision_webhook_secret(&ProvisionWebhookSecretRequest {
            correlation_id: "c2".into(),
            provider_id: GITEA_PROVIDER_ID.into(),
            link_id: link_id.to_owned(),
        })
        .await
        .unwrap();
    let ct2 = decode_ciphertext_b64(&prov2.webhook_secret_ciphertext_b64).unwrap();
    fx.store
        .set_link_webhook_secret(link_id, Some(&ct2))
        .await
        .unwrap();
    let (st_old, _, _) = fx.post_webhook(link_id, Some(sig1), body).await;
    assert_eq!(st_old, StatusCode::UNAUTHORIZED);
    let sig2 = hmac_sha256_hex(prov2.webhook_secret.as_bytes(), body);
    let (st_new, _, b_new) = fx.post_webhook(link_id, Some(&sig2), body).await;
    assert_eq!(st_new, StatusCode::ACCEPTED);
    assert_eq!(b_new["joined"], true);
    fx.store
        .set_link_webhook_secret(link_id, None)
        .await
        .unwrap();
    let (st_off, _, _) = fx.post_webhook(link_id, Some(&sig2), body).await;
    assert_eq!(st_off, StatusCode::NOT_FOUND);
}

pub(super) async fn create_temp_database(admin_url: &str) -> String {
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

pub(super) async fn init_schema_and_project(pool: &PgPool) -> Identity {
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

pub(super) fn parse_http_response(raw: &[u8]) -> (StatusCode, String, Value) {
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

pub(super) fn hmac_sha256_hex(secret: &[u8], body: &[u8]) -> String {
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
