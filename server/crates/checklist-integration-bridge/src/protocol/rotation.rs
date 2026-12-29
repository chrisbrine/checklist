//! Server-side single-flight OAuth credential rotation protocol and store trait (`CL-1031`).

use std::fmt;
use std::future::Future;
use std::pin::Pin;

use checklist_integration_core::{CredentialKind, IntegrationReasonCode, IntegrationRefusalCode};
use serde::{Deserialize, Serialize};
use time::{OffsetDateTime, serde::rfc3339::option as opt_rfc3339};

use crate::error::EdgeClientError;
use crate::protocol::{
    EdgeCredentialInput, EdgeExecuteRequest, EdgeOperation, decode_ciphertext_b64,
};

pub const ROUTE_REFRESH_OAUTH: &str = "/internal/integration-edge/refresh-oauth";

/// Wire code emitted by `checklist-integration-edge` when an OAuth access token needs refresh.
pub const OAUTH_REFRESH_REQUIRED_CODE: &str = "OAUTH_REFRESH_REQUIRED";

/// Boxed `Send` future returned by `CredentialRotationStore`.
pub type RotationFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RefreshOAuthRequest {
    pub correlation_id: String,
    pub provider_id: String,
    pub connection_id: String,
    pub ciphertext_b64: String,
    pub key_version: i16,
    pub host: String,
}

impl fmt::Debug for RefreshOAuthRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RefreshOAuthRequest([REDACTED])")
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RefreshOAuthResponse {
    pub credential_ciphertext_b64: String,
    pub credential_key_version: i16,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "opt_rfc3339")]
    pub expires_at: Option<OffsetDateTime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_client_id: Option<String>,
}

/// Latest persisted ciphertext metadata loaded before or after single-flight OAuth rotation.
#[derive(Clone, Eq, PartialEq)]
pub struct StoredCiphertext {
    pub ciphertext_b64: String,
    pub key_version: i16,
    pub expires_at: Option<OffsetDateTime>,
}

/// Compare-and-swap update persisted atomically before releasing the single-flight refresh lock.
#[derive(Clone, Eq, PartialEq)]
pub struct RotatedCiphertextUpdate {
    pub provider_id: String,
    pub connection_id: String,
    expected_ciphertext_b64: String,
    new_ciphertext_b64: String,
    pub new_key_version: i16,
    pub new_expires_at: Option<OffsetDateTime>,
    pub oauth_client_id: Option<String>,
}

impl StoredCiphertext {
    pub fn from_refresh(resp: RefreshOAuthResponse) -> Self {
        Self {
            ciphertext_b64: resp.credential_ciphertext_b64,
            key_version: resp.credential_key_version,
            expires_at: resp.expires_at,
        }
    }
}

impl RotatedCiphertextUpdate {
    pub fn from_refresh(
        provider_id: &str,
        connection_id: &str,
        expected_ciphertext_b64: String,
        resp: &RefreshOAuthResponse,
    ) -> Self {
        Self {
            provider_id: provider_id.to_owned(),
            connection_id: connection_id.to_owned(),
            expected_ciphertext_b64,
            new_ciphertext_b64: resp.credential_ciphertext_b64.clone(),
            new_key_version: resp.credential_key_version,
            new_expires_at: resp.expires_at,
            oauth_client_id: resp.oauth_client_id.clone(),
        }
    }

    pub fn decode_ciphertexts(&self) -> Result<(Vec<u8>, Vec<u8>), EdgeClientError> {
        let expected = decode_ciphertext_b64(&self.expected_ciphertext_b64)
            .map_err(|_| EdgeClientError::InvalidResponse)?;
        let next = decode_ciphertext_b64(&self.new_ciphertext_b64)
            .map_err(|_| EdgeClientError::InvalidResponse)?;
        Ok((expected, next))
    }
}

impl fmt::Debug for StoredCiphertext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("StoredCiphertext([REDACTED])")
    }
}

impl fmt::Debug for RotatedCiphertextUpdate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RotatedCiphertextUpdate([REDACTED])")
    }
}

/// Persistence adapter used by `IntegrationEdgeClient` to serialize single-use refresh rotation.
pub trait CredentialRotationStore: Send + Sync {
    fn load_ciphertext<'a>(
        &'a self,
        connection_id: &'a str,
    ) -> RotationFuture<'a, Result<Option<StoredCiphertext>, EdgeClientError>>;

    fn persist_rotated<'a>(
        &'a self,
        update: RotatedCiphertextUpdate,
    ) -> RotationFuture<'a, Result<bool, EdgeClientError>>;
}

/// Build a `CredentialRotationStore` backed by any `IntegrationStore`-compatible store handle.
#[macro_export]
macro_rules! integration_store_rotation {
    ($store_ty:ty, $store:expr) => {{
        struct StoreRotation($store_ty);
        impl $crate::protocol::CredentialRotationStore for StoreRotation {
            fn load_ciphertext<'a>(
                &'a self,
                connection_id: &'a str,
            ) -> $crate::protocol::RotationFuture<
                'a,
                Result<Option<$crate::protocol::StoredCiphertext>, $crate::error::EdgeClientError>,
            > {
                Box::pin(async move {
                    let meta = self
                        .0
                        .load_connection_ciphertext_meta(connection_id)
                        .await
                        .map_err(|_| $crate::error::EdgeClientError::TransportUnavailable)?;
                    Ok(meta.map(|m| $crate::protocol::StoredCiphertext {
                        ciphertext_b64: $crate::protocol::encode_ciphertext_b64(&m.ciphertext),
                        key_version: m.key_version,
                        expires_at: m.expires_at,
                    }))
                })
            }
            fn persist_rotated<'a>(
                &'a self,
                update: $crate::protocol::RotatedCiphertextUpdate,
            ) -> $crate::protocol::RotationFuture<'a, Result<bool, $crate::error::EdgeClientError>>
            {
                Box::pin(async move {
                    let (expected, rotated) = update.decode_ciphertexts()?;
                    self.0
                        .rotate_oauth_credential(
                            &checklist_store_integrations::RotateOAuthCredentialInput {
                                connection_id: &update.connection_id,
                                provider_id: &update.provider_id,
                                expected_ciphertext: &expected,
                                new_ciphertext: &rotated,
                                new_key_version: update.new_key_version,
                                new_expires_at: update.new_expires_at,
                                oauth_client_id: update.oauth_client_id.as_deref(),
                            },
                        )
                        .await
                        .map_err(|_| $crate::error::EdgeClientError::TransportUnavailable)
                })
            }
        }
        std::sync::Arc::new(StoreRotation($store))
    }};
}

pub fn is_oauth_refresh_required(err: &EdgeClientError) -> bool {
    matches!(
        err,
        EdgeClientError::EdgeRefused {
            status: 409,
            code,
            ..
        } if code == OAUTH_REFRESH_REQUIRED_CODE
    )
}

pub fn expired_oauth_refusal() -> EdgeClientError {
    EdgeClientError::EdgeRefused {
        status: 422,
        code: IntegrationRefusalCode::IntegrationCredentialValidationFailed
            .as_str()
            .to_owned(),
        reason_code: Some(IntegrationReasonCode::CredentialExpired),
        missing_permissions: Vec::new(),
        retry_after_at: None,
        message: "OAuth token expired and could not be refreshed; reauthorize account".to_owned(),
    }
}

pub fn rejected_oauth_refusal() -> EdgeClientError {
    EdgeClientError::EdgeRefused {
        status: 422,
        code: IntegrationRefusalCode::IntegrationCredentialValidationFailed
            .as_str()
            .to_owned(),
        reason_code: Some(IntegrationReasonCode::CredentialRejected),
        missing_permissions: Vec::new(),
        retry_after_at: None,
        message: "OAuth connection was revoked during token refresh".to_owned(),
    }
}

pub fn oauth_ciphertext_fields(req: &EdgeExecuteRequest) -> Option<(&str, &str, &str)> {
    match &req.credential {
        EdgeCredentialInput::Ciphertext {
            connection_id,
            credential_kind: CredentialKind::OauthToken,
            ciphertext_b64,
            host,
            ..
        } => Some((
            connection_id.as_str(),
            ciphertext_b64.as_str(),
            host.as_str(),
        )),
        _ => None,
    }
}

pub fn build_refresh_request(
    req: &EdgeExecuteRequest,
    connection_id: &str,
    host: &str,
    loaded: &StoredCiphertext,
) -> RefreshOAuthRequest {
    RefreshOAuthRequest {
        correlation_id: req.correlation_id.clone(),
        provider_id: req.provider_id.clone(),
        connection_id: connection_id.to_owned(),
        ciphertext_b64: loaded.ciphertext_b64.clone(),
        key_version: loaded.key_version,
        host: host.to_owned(),
    }
}

pub fn with_updated_ciphertext(
    req: &EdgeExecuteRequest,
    next: StoredCiphertext,
) -> EdgeExecuteRequest {
    let mut updated = req.clone();
    if let EdgeCredentialInput::Ciphertext {
        ciphertext_b64,
        key_version,
        expires_at,
        ..
    } = &mut updated.credential
    {
        *ciphertext_b64 = next.ciphertext_b64;
        *key_version = next.key_version;
        *expires_at = next.expires_at;
    }
    updated
}

pub fn derive_scope_key(operation: &EdgeOperation, explicit: Option<&str>) -> Option<String> {
    if let Some(key) = explicit.filter(|k| !k.is_empty()) {
        return Some(key.to_owned());
    }
    match operation {
        EdgeOperation::ListChangedItems { scope, .. }
        | EdgeOperation::FetchItemFull { scope, .. }
        | EdgeOperation::DownloadAttachment { scope, .. }
        | EdgeOperation::ApplyAction { scope, .. } => Some(scope.canonical_id.clone()),
        EdgeOperation::ValidateCredential
        | EdgeOperation::ListScopes { .. }
        | EdgeOperation::DiscoverScopes(_) => None,
    }
}
