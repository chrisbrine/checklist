//! Secret resolution and edge ciphertext HMAC verification for Gitea webhook nudges (`CL-754`).

use std::path::PathBuf;

use axum::http::{Extensions, HeaderMap, StatusCode};
use axum::response::Response;
use checklist_integration_core::{IntegrationRefusalCode, WebhookHeaders};
use checklist_integration_edge::{
    EdgeClientError, IntegrationEdgeClient, VerifyWebhookNudgeRequest, encode_ciphertext_b64,
    read_private_file,
};
use checklist_integration_gitea::{
    GITEA_DELIVERY_HEADER, GITEA_EVENT_HEADER, GITEA_PROVIDER_ID, GITEA_SIGNATURE_HEADER,
    verify_gitea_webhook_signature,
};
use checklist_store_integrations::IntegrationLinkRecord;
use serde_json::json;

use super::{
    ENV_WEBHOOK_SECRETS_DIR, SecretFuture, WebhookSecretResolver, WebhookState, error_response,
    invalid_signature_response,
};

const MAX_WEBHOOK_SECRET_BYTES: usize = 4 * 1024;

pub(super) struct DirSecretResolver {
    dir: Option<PathBuf>,
}

impl DirSecretResolver {
    pub(super) fn from_env() -> Self {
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

pub(super) async fn verify_nudge_signature(
    state: &WebhookState,
    ext: &Extensions,
    link: &IntegrationLinkRecord,
    headers: &HeaderMap,
    raw_body: &[u8],
) -> Result<(), Response> {
    let webhook_headers = extract_gitea_headers(headers);
    if let Some(mut secret) = state.resolver.resolve_secret(link).await {
        let verified = verify_gitea_webhook_signature(&webhook_headers, raw_body, &secret);
        secret.fill(0);
        drop(secret);
        return verified
            .map(|_| ())
            .map_err(|_| invalid_signature_response(ext));
    }
    let Some(edge) = &state.edge else {
        return Err(invalid_signature_response(ext));
    };
    verify_via_edge_ciphertext(state, edge, ext, link, webhook_headers, raw_body).await
}

async fn verify_via_edge_ciphertext(
    state: &WebhookState,
    edge: &IntegrationEdgeClient,
    ext: &Extensions,
    link: &IntegrationLinkRecord,
    headers: WebhookHeaders,
    raw_body: &[u8],
) -> Result<(), Response> {
    let ct = match state.store.load_link_webhook_secret(&link.id).await {
        Ok(Some(ct)) => ct,
        Ok(None) => return Err(invalid_signature_response(ext)),
        Err(_) => {
            return Err(error_response(
                ext,
                StatusCode::SERVICE_UNAVAILABLE,
                "SERVICE_UNAVAILABLE",
                json!({}),
            ));
        }
    };
    let req = VerifyWebhookNudgeRequest {
        correlation_id: uuid::Uuid::new_v4().to_string(),
        provider_id: GITEA_PROVIDER_ID.to_owned(),
        link_id: link.id.clone(),
        webhook_secret_ciphertext_b64: encode_ciphertext_b64(&ct),
        headers,
        raw_body_b64: encode_ciphertext_b64(raw_body),
    };
    match edge.verify_webhook_nudge(&req).await {
        Ok(resp) if resp.verified => Ok(()),
        Ok(_) => Err(invalid_signature_response(ext)),
        Err(EdgeClientError::EdgeRefused { code, .. })
            if code == IntegrationRefusalCode::IntegrationWebhookSignatureInvalid.as_str() =>
        {
            Err(invalid_signature_response(ext))
        }
        Err(_) => Err(error_response(
            ext,
            StatusCode::SERVICE_UNAVAILABLE,
            IntegrationRefusalCode::IntegrationEdgeUnavailable.as_str(),
            json!({}),
        )),
    }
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

fn is_safe_secret_filename(link_id: &str) -> bool {
    !link_id.is_empty()
        && link_id.len() <= 128
        && link_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}
