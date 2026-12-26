//! Optional Gitea webhook nudge HTTP route (`docs/external-integrations.md` §1.7, §7.2, §8.3).
//!
//! Mounts `POST /v1/integrations/webhooks/gitea/{link_id}`. Verifies `X-Gitea-Signature`
//! (HMAC-SHA256) in constant time over raw HTTP body bytes before discarding the payload
//! completely; never parses JSON or trusts payload fields, and only starts or joins a
//! per-project check run for the linked project.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use axum::body::{Body, Bytes, to_bytes};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse as _, Response};
use axum::routing::post;
use axum::{Extension, Json, Router};
use checklist_api_integrations::registry::shared_provider_registry;
use checklist_api_registry_core::{RegistryCore, no_store};
use checklist_domain::identity::identifier_valid;
use checklist_integration_core::{
    IntegrationProviderRegistry, IntegrationRefusalCode, WebhookHeaders,
};
use checklist_integration_edge::read_private_file;
use checklist_integration_gitea::{
    GITEA_DELIVERY_HEADER, GITEA_EVENT_HEADER, GITEA_PROVIDER_ID, GITEA_SIGNATURE_HEADER,
    verify_gitea_webhook_signature,
};
use checklist_integration_runner::server_hook::spawn_check_run_for_store;
use checklist_integration_runner::{
    CheckScope, CheckStartRequest, RunnerError, start_or_join_check,
};
use checklist_store_core::Primary;
use checklist_store_integrations::{
    CheckRunTrigger, IntegrationLinkRecord, IntegrationStore, IntegrationStoreError, LinkState,
};
use serde_json::{Value, json};

/// Deployment route template for Gitea webhook nudges (§7.2, §8.3).
pub(crate) const ROUTE_PATH: &str = "/v1/integrations/webhooks/gitea/{link_id}";
/// Optional directory containing mode-0600 per-link webhook secret files named `<link_id>`.
pub(crate) const ENV_WEBHOOK_SECRETS_DIR: &str = "CHECKLIST_GITEA_WEBHOOK_SECRETS_DIR";

const WEBHOOK_TRIGGER_PRINCIPAL: &str = "service:integration-gitea-webhook";
const MAX_WEBHOOK_BODY_BYTES: usize = 256 * 1024;
const MAX_WEBHOOK_SECRET_BYTES: usize = 4 * 1024;

pub(crate) type SecretFuture<'a> = Pin<Box<dyn Future<Output = Option<Vec<u8>>> + Send + 'a>>;

/// Resolves the per-link HMAC secret for an active Gitea link without logging or exposing it.
pub(crate) trait WebhookSecretResolver: Send + Sync {
    fn resolve_secret<'a>(&'a self, link: &'a IntegrationLinkRecord) -> SecretFuture<'a>;
}

struct DirSecretResolver {
    dir: Option<PathBuf>,
}

impl DirSecretResolver {
    fn from_env() -> Self {
        let dir = std::env::var(ENV_WEBHOOK_SECRETS_DIR)
            .ok()
            .map(|raw| raw.trim().to_owned())
            .filter(|raw| !raw.is_empty())
            .map(PathBuf::from);
        Self { dir }
    }
}

impl WebhookSecretResolver for DirSecretResolver {
    fn resolve_secret<'a>(&'a self, link: &'a IntegrationLinkRecord) -> SecretFuture<'a> {
        let target = self
            .dir
            .as_ref()
            .filter(|_| link.has_webhook_secret && is_safe_secret_filename(&link.id))
            .map(|root| root.join(&link.id));
        Box::pin(async move {
            let path = target?;
            let raw = read_private_file(&path, MAX_WEBHOOK_SECRET_BYTES).ok()?;
            let trimmed = raw.trim_ascii().to_vec();
            (!trimmed.is_empty()).then_some(trimmed)
        })
    }
}

#[derive(Clone)]
struct RuntimeSpawn(Arc<Primary>, Arc<IntegrationProviderRegistry>);

#[derive(Clone)]
struct WebhookState {
    store: IntegrationStore,
    resolver: Arc<dyn WebhookSecretResolver>,
}

/// Build the Gitea webhook nudge router wired to `RegistryCore`'s bounded `IntegrationStore`.
pub(crate) fn router(core: RegistryCore) -> Router {
    let cfg = core.config();
    router_with_resolver(
        cfg.store.integrations().clone(),
        Arc::new(DirSecretResolver::from_env()),
    )
    .layer(Extension(RuntimeSpawn(
        cfg.store.primary(),
        shared_provider_registry(),
    )))
}

/// Build the Gitea webhook nudge router with an explicit per-link secret resolver.
pub(crate) fn router_with_resolver(
    store: IntegrationStore,
    resolver: Arc<dyn WebhookSecretResolver>,
) -> Router {
    let state = WebhookState { store, resolver };
    Router::new()
        .route(ROUTE_PATH, post(handle_gitea_nudge))
        .with_state(state)
}

async fn handle_gitea_nudge(
    State(state): State<WebhookState>,
    spawn: Option<Extension<RuntimeSpawn>>,
    Path(link_id): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let raw_body = match read_bounded_body(body).await {
        Ok(bytes) => bytes,
        Err(resp) => return resp,
    };
    let link = match load_eligible_gitea_link(&state.store, &link_id).await {
        Ok(link) => link,
        Err(resp) => return resp,
    };
    if let Err(resp) = verify_nudge_signature(&state, &link, &headers, &raw_body).await {
        return resp;
    }
    // Discard the raw body immediately; webhook payloads are never parsed, trusted, or stored.
    drop(raw_body);
    enqueue_or_join_project_check(&state.store, spawn.map(|Extension(s)| s), &link.project_id).await
}

async fn read_bounded_body(body: Body) -> Result<Bytes, Response> {
    to_bytes(body, MAX_WEBHOOK_BODY_BYTES).await.map_err(|_| {
        error_response(
            StatusCode::PAYLOAD_TOO_LARGE,
            "PAYLOAD_TOO_LARGE",
            json!({ "max_bytes": MAX_WEBHOOK_BODY_BYTES }),
        )
    })
}

async fn load_eligible_gitea_link(
    store: &IntegrationStore,
    link_id: &str,
) -> Result<IntegrationLinkRecord, Response> {
    if !identifier_valid(link_id) {
        return Err(not_found_response());
    }
    let link = match store.get_link(link_id).await {
        Ok(record) => record,
        Err(IntegrationStoreError::NotFound) => return Err(not_found_response()),
        Err(_) => {
            return Err(error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                "SERVICE_UNAVAILABLE",
                json!({}),
            ));
        }
    };
    validate_link_eligibility(link)
}

fn validate_link_eligibility(
    link: IntegrationLinkRecord,
) -> Result<IntegrationLinkRecord, Response> {
    let disabled = link.removed_at.is_some()
        || link.provider_id != GITEA_PROVIDER_ID
        || !link.has_webhook_secret
        || link.state == LinkState::NoAccount;
    if disabled {
        return Err(not_found_response());
    }
    if link.state == LinkState::PausedRestore {
        return Err(error_response(
            StatusCode::CONFLICT,
            IntegrationRefusalCode::IntegrationLinkPausedRestore.as_str(),
            json!({}),
        ));
    }
    Ok(link)
}

async fn verify_nudge_signature(
    state: &WebhookState,
    link: &IntegrationLinkRecord,
    headers: &HeaderMap,
    raw_body: &[u8],
) -> Result<(), Response> {
    let Some(mut secret) = state.resolver.resolve_secret(link).await else {
        return Err(invalid_signature_response());
    };
    let webhook_headers = extract_gitea_headers(headers);
    let verified = verify_gitea_webhook_signature(&webhook_headers, raw_body, &secret);
    secret.fill(0);
    drop(secret);
    verified
        .map(|_| ())
        .map_err(|_| invalid_signature_response())
}

fn extract_gitea_headers(headers: &HeaderMap) -> WebhookHeaders {
    let mut out = WebhookHeaders::default();
    for name in [
        GITEA_SIGNATURE_HEADER,
        GITEA_EVENT_HEADER,
        GITEA_DELIVERY_HEADER,
    ] {
        if let Some(value) = headers.get(name).and_then(|val| val.to_str().ok()) {
            out.insert(name, value.to_owned());
        }
    }
    out
}

async fn enqueue_or_join_project_check(
    store: &IntegrationStore,
    spawn: Option<RuntimeSpawn>,
    project_id: &str,
) -> Response {
    let request = CheckStartRequest {
        scope: CheckScope::Project(project_id.to_owned()),
        trigger: CheckRunTrigger::WebhookNudge,
        triggered_by: WEBHOOK_TRIGGER_PRINCIPAL.to_owned(),
        observer_operation_id: None,
    };
    match start_or_join_check(store, &request).await {
        Ok(accepted) => {
            if let Some(RuntimeSpawn(primary, registry)) = spawn {
                spawn_check_run_for_store(
                    primary,
                    store.clone(),
                    registry,
                    accepted.run_id.clone(),
                );
            }
            json_no_store(
                StatusCode::ACCEPTED,
                json!({
                    "ok": true,
                    "joined": accepted.joined,
                    "check_run_id": accepted.run_id,
                }),
            )
        }
        Err(err) => {
            let status = runner_error_status(&err);
            error_response(status, err.code(), json!({}))
        }
    }
}

fn runner_error_status(err: &RunnerError) -> StatusCode {
    match err {
        RunnerError::InvalidInput(_) => StatusCode::BAD_REQUEST,
        RunnerError::Store(IntegrationStoreError::NotFound) => StatusCode::NOT_FOUND,
        RunnerError::Store(
            IntegrationStoreError::Conflict(_) | IntegrationStoreError::RevisionConflict { .. },
        ) => StatusCode::CONFLICT,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    }
}

fn is_safe_secret_filename(link_id: &str) -> bool {
    !link_id.is_empty()
        && link_id.len() <= 128
        && link_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn not_found_response() -> Response {
    error_response(StatusCode::NOT_FOUND, "NOT_FOUND", json!({}))
}

fn invalid_signature_response() -> Response {
    error_response(
        StatusCode::UNAUTHORIZED,
        IntegrationRefusalCode::IntegrationWebhookSignatureInvalid.as_str(),
        json!({}),
    )
}

fn error_response(status: StatusCode, code: &str, details: Value) -> Response {
    json_no_store(
        status,
        json!({ "error": { "code": code, "details": details } }),
    )
}

fn json_no_store(status: StatusCode, body: Value) -> Response {
    let mut resp = (status, Json(body)).into_response();
    no_store(&mut resp);
    resp
}
