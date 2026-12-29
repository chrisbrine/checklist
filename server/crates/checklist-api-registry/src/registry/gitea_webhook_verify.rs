//! Secret resolution, replay cache, and edge ciphertext HMAC verification for Gitea webhooks (`CL-754`, `CL-998`).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::http::{Extensions, HeaderMap, StatusCode};
use axum::response::Response;
use checklist_integration_core::{IntegrationRefusalCode, WebhookHeaders};
use checklist_integration_edge::auth::zeroize_bytes;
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
const MAX_DELIVERY_ID_BYTES: usize = 128;
const REPLAY_TTL: Duration = Duration::from_secs(15 * 60);
const MAX_REPLAY_ENTRIES: usize = 4096;

#[derive(Default)]
pub(super) struct DeliveryReplayCache {
    seen: Mutex<HashMap<(String, String), Instant>>,
}

impl DeliveryReplayCache {
    /// Record `(link_id, delivery_id)` if unseen and unexpired; returns `false` on replay.
    pub(super) fn record_if_new(&self, link_id: &str, delivery_id: &str) -> bool {
        let Ok(mut guard) = self.seen.lock() else {
            return true;
        };
        let now = Instant::now();
        guard.retain(|_, exp| *exp > now);
        let key = (link_id.to_owned(), delivery_id.to_owned());
        if guard.contains_key(&key) {
            return false;
        }
        if guard.len() >= MAX_REPLAY_ENTRIES
            && let Some(oldest) = guard
                .iter()
                .min_by_key(|(_, exp)| **exp)
                .map(|(k, _)| k.clone())
        {
            guard.remove(&oldest);
        }
        guard.insert(key, now + REPLAY_TTL);
        true
    }

    pub(super) fn remove(&self, link_id: &str, delivery_id: &str) {
        if let Ok(mut guard) = self.seen.lock() {
            guard.remove(&(link_id.to_owned(), delivery_id.to_owned()));
        }
    }
}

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
            let path = target?;
            tokio::task::spawn_blocking(move || read_trimmed_secret_file(&path))
                .await
                .ok()?
        })
    }
}

fn read_trimmed_secret_file(path: &std::path::Path) -> Option<Vec<u8>> {
    let mut raw = read_private_file(path, MAX_WEBHOOK_SECRET_BYTES).ok()?;
    let trimmed = raw.trim_ascii().to_vec();
    zeroize_bytes(&mut raw);
    (!trimmed.is_empty()).then_some(trimmed)
}

pub(super) async fn verify_nudge_signature(
    state: &WebhookState,
    ext: &Extensions,
    link: &IntegrationLinkRecord,
    headers: &HeaderMap,
    raw_body: &[u8],
) -> Result<Option<String>, Response> {
    let (webhook_headers, delivery_id) = extract_gitea_headers(ext, headers)?;
    if let Some(mut secret) = state.resolver.resolve_secret(link).await {
        let verified = verify_gitea_webhook_signature(&webhook_headers, raw_body, &secret);
        zeroize_bytes(&mut secret);
        drop(secret);
        return verified
            .map(|_| delivery_id)
            .map_err(|_| invalid_signature_response(ext));
    }
    let Some(edge) = &state.edge else {
        return Err(invalid_signature_response(ext));
    };
    verify_via_edge_ciphertext(state, edge, ext, link, webhook_headers, raw_body).await?;
    Ok(delivery_id)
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

fn extract_gitea_headers(
    ext: &Extensions,
    headers: &HeaderMap,
) -> Result<(WebhookHeaders, Option<String>), Response> {
    let sig = single_header(headers, GITEA_SIGNATURE_HEADER)
        .and_then(|opt| opt.filter(|s| !s.trim().is_empty()).ok_or(()))
        .map_err(|()| invalid_signature_response(ext))?;
    let delivery = single_header(headers, GITEA_DELIVERY_HEADER)
        .map_err(|()| invalid_signature_response(ext))?
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty());
    if delivery
        .as_deref()
        .is_some_and(|id| id.len() > MAX_DELIVERY_ID_BYTES || id.chars().any(char::is_control))
    {
        return Err(invalid_signature_response(ext));
    }
    let mut out = WebhookHeaders::default();
    out.insert(GITEA_SIGNATURE_HEADER, sig);
    if let Ok(Some(event)) = single_header(headers, GITEA_EVENT_HEADER) {
        out.insert(GITEA_EVENT_HEADER, event);
    }
    if let Some(ref id) = delivery {
        out.insert(GITEA_DELIVERY_HEADER, id.clone());
    }
    Ok((out, delivery))
}

fn single_header(headers: &HeaderMap, name: &str) -> Result<Option<String>, ()> {
    let mut iter = headers.get_all(name).iter();
    let Some(first) = iter.next() else {
        return Ok(None);
    };
    if iter.next().is_some() {
        return Err(());
    }
    first.to_str().map(|s| Some(s.to_owned())).map_err(|_| ())
}

fn is_safe_secret_filename(link_id: &str) -> bool {
    !link_id.is_empty()
        && link_id.len() <= 128
        && link_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn duplicate_signature_or_delivery_headers_are_rejected() {
        let ext = Extensions::new();
        let mut dup_sig = HeaderMap::new();
        dup_sig.append(GITEA_SIGNATURE_HEADER, HeaderValue::from_static("aabb"));
        dup_sig.append(GITEA_SIGNATURE_HEADER, HeaderValue::from_static("ccdd"));
        let err = extract_gitea_headers(&ext, &dup_sig).unwrap_err();
        assert_eq!(err.status(), StatusCode::UNAUTHORIZED);

        let mut dup_del = HeaderMap::new();
        dup_del.insert(GITEA_SIGNATURE_HEADER, HeaderValue::from_static("aabb"));
        dup_del.append(GITEA_DELIVERY_HEADER, HeaderValue::from_static("d-1"));
        dup_del.append(GITEA_DELIVERY_HEADER, HeaderValue::from_static("d-2"));
        let err = extract_gitea_headers(&ext, &dup_del).unwrap_err();
        assert_eq!(err.status(), StatusCode::UNAUTHORIZED);

        let mut long_del = HeaderMap::new();
        long_del.insert(GITEA_SIGNATURE_HEADER, HeaderValue::from_static("aabb"));
        long_del.insert(
            GITEA_DELIVERY_HEADER,
            HeaderValue::from_str(&"x".repeat(MAX_DELIVERY_ID_BYTES + 1)).unwrap(),
        );
        assert_eq!(
            extract_gitea_headers(&ext, &long_del).unwrap_err().status(),
            StatusCode::UNAUTHORIZED
        );

        let mut ok = HeaderMap::new();
        ok.insert(GITEA_SIGNATURE_HEADER, HeaderValue::from_static("aabb"));
        ok.insert(GITEA_DELIVERY_HEADER, HeaderValue::from_static("deliv-42"));
        let (hdrs, delivery) = extract_gitea_headers(&ext, &ok).expect("valid single headers");
        assert_eq!(delivery.as_deref(), Some("deliv-42"));
        assert_eq!(hdrs.get(GITEA_SIGNATURE_HEADER), Some("aabb"));
    }

    #[test]
    fn replay_cache_deduplicates_per_link_and_allows_rollback_on_error() {
        let cache = DeliveryReplayCache::default();
        assert!(cache.record_if_new("link-1", "deliv-1"));
        assert!(!cache.record_if_new("link-1", "deliv-1"));
        assert!(cache.record_if_new("link-2", "deliv-1"));
        cache.remove("link-1", "deliv-1");
        assert!(cache.record_if_new("link-1", "deliv-1"));
    }
}
