//! Optional Gitea webhook nudge HTTP route (`docs/external-integrations.md` §1.7, §7.2, §8.3).
//!
//! Mounts `POST /v1/integrations/webhooks/gitea/{link_id}` on the dedicated raw-body webhook
//! ingress lane. Verifies `X-Gitea-Signature` (HMAC-SHA256) in constant time over raw HTTP body
//! bytes before checking pause state or discarding the payload completely; never parses JSON or
//! trusts payload fields, encodes every response with `BudgetedOutput` + `no-store` + `nosniff`,
//! and only starts or joins a per-project check run for the linked project.

use std::{future::Future, path::PathBuf, pin::Pin, sync::Arc};

use axum::body::{Body, Bytes, to_bytes};
use axum::extract::{Path, Request, State};
use axum::http::{Extensions, HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse as _, Response};
use axum::{Extension, Json, Router, routing::post};
use checklist_api::base::framing::FrameBudget;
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
            let raw = read_private_file(&target?, MAX_WEBHOOK_SECRET_BYTES).ok()?;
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
    let spawn = RuntimeSpawn(cfg.store.primary(), shared_provider_registry());
    router_with_resolver(
        cfg.store.integrations().clone(),
        Arc::new(DirSecretResolver::from_env()),
    )
    .layer(Extension(spawn))
    .layer(Extension(core))
}

/// Build the Gitea webhook nudge router with an explicit per-link secret resolver.
pub(crate) fn router_with_resolver(
    store: IntegrationStore,
    resolver: Arc<dyn WebhookSecretResolver>,
) -> Router {
    Router::new()
        .route(ROUTE_PATH, post(handle_gitea_nudge))
        .with_state(WebhookState { store, resolver })
}

async fn handle_gitea_nudge(
    State(state): State<WebhookState>,
    Path(link_id): Path<String>,
    request: Request,
) -> Response {
    let (mut parts, body) = request.into_parts();
    let spawn = parts.extensions.remove::<RuntimeSpawn>();
    let ext = &parts.extensions;
    let raw_body = match read_bounded_body(ext, body).await {
        Ok(bytes) => bytes,
        Err(resp) => return resp,
    };
    let link = match load_gitea_link(&state, ext, &link_id).await {
        Ok(link) => link,
        Err(resp) => return resp,
    };
    if let Err(resp) = verify_nudge_signature(&state, ext, &link, &parts.headers, &raw_body).await {
        return resp;
    }
    // Discard the raw body immediately; webhook payloads are never parsed, trusted, or stored.
    drop(raw_body);
    if link.state == LinkState::PausedRestore {
        let code = IntegrationRefusalCode::IntegrationLinkPausedRestore.as_str();
        return error_response(ext, StatusCode::CONFLICT, code, json!({}));
    }
    enqueue_or_join_project_check(&state, ext, spawn, &link.project_id).await
}

async fn read_bounded_body(ext: &Extensions, body: Body) -> Result<Bytes, Response> {
    to_bytes(body, MAX_WEBHOOK_BODY_BYTES).await.map_err(|_| {
        error_response(
            ext,
            StatusCode::PAYLOAD_TOO_LARGE,
            "PAYLOAD_TOO_LARGE",
            json!({ "max_bytes": MAX_WEBHOOK_BODY_BYTES }),
        )
    })
}

async fn load_gitea_link(
    state: &WebhookState,
    ext: &Extensions,
    link_id: &str,
) -> Result<IntegrationLinkRecord, Response> {
    if !identifier_valid(link_id) {
        return Err(not_found_response(ext));
    }
    let link = match state.store.get_link(link_id).await {
        Ok(record) => record,
        Err(IntegrationStoreError::NotFound) => return Err(not_found_response(ext)),
        Err(_) => {
            return Err(error_response(
                ext,
                StatusCode::SERVICE_UNAVAILABLE,
                "SERVICE_UNAVAILABLE",
                json!({}),
            ));
        }
    };
    let disabled = link.removed_at.is_some()
        || link.provider_id != GITEA_PROVIDER_ID
        || !link.has_webhook_secret
        || link.state == LinkState::NoAccount;
    if disabled {
        return Err(not_found_response(ext));
    }
    Ok(link)
}

async fn verify_nudge_signature(
    state: &WebhookState,
    ext: &Extensions,
    link: &IntegrationLinkRecord,
    headers: &HeaderMap,
    raw_body: &[u8],
) -> Result<(), Response> {
    let Some(mut secret) = state.resolver.resolve_secret(link).await else {
        return Err(invalid_signature_response(ext));
    };
    let webhook_headers = extract_gitea_headers(headers);
    let verified = verify_gitea_webhook_signature(&webhook_headers, raw_body, &secret);
    secret.fill(0);
    drop(secret);
    verified
        .map(|_| ())
        .map_err(|_| invalid_signature_response(ext))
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
    state: &WebhookState,
    ext: &Extensions,
    spawn: Option<RuntimeSpawn>,
    project_id: &str,
) -> Response {
    let request = CheckStartRequest {
        scope: CheckScope::Project(project_id.to_owned()),
        trigger: CheckRunTrigger::WebhookNudge,
        triggered_by: WEBHOOK_TRIGGER_PRINCIPAL.to_owned(),
        observer_operation_id: None,
    };
    match start_or_join_check(&state.store, &request).await {
        Ok(accepted) => {
            if let Some(RuntimeSpawn(primary, registry)) = spawn {
                let run_id = accepted.run_id.clone();
                spawn_check_run_for_store(primary, state.store.clone(), registry, run_id);
            }
            let body = json!({
                "ok": true,
                "joined": accepted.joined,
                "check_run_id": accepted.run_id,
            });
            encode_json(ext, StatusCode::ACCEPTED, body)
        }
        Err(err) => error_response(ext, runner_error_status(&err), err.code(), json!({})),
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

fn not_found_response(ext: &Extensions) -> Response {
    error_response(ext, StatusCode::NOT_FOUND, "NOT_FOUND", json!({}))
}

fn invalid_signature_response(ext: &Extensions) -> Response {
    let code = IntegrationRefusalCode::IntegrationWebhookSignatureInvalid.as_str();
    error_response(ext, StatusCode::UNAUTHORIZED, code, json!({}))
}

fn error_response(ext: &Extensions, status: StatusCode, code: &str, details: Value) -> Response {
    encode_json(
        ext,
        status,
        json!({ "error": { "code": code, "details": details } }),
    )
}

fn encode_json(ext: &Extensions, status: StatusCode, body: Value) -> Response {
    let mut resp = if let Some(core) = ext.get::<RegistryCore>() {
        core.json(ext, &body, status)
    } else if let Some(budget) = ext.get::<FrameBudget>() {
        budget.project_json(&body).map_or_else(
            |err| err.status().into_response(),
            |proj| {
                let mut r = proj.into_response();
                *r.status_mut() = status;
                no_store(&mut r);
                r
            },
        )
    } else {
        let mut r = (status, Json(body)).into_response();
        no_store(&mut r);
        r
    };
    resp.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    resp
}
