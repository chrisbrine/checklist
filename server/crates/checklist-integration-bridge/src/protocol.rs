//! Typed private server<->edge HTTP wire protocol (`docs/external-integrations.md` §7.2).

mod http_helpers;
mod oauth_bundle;
mod oauth_reply;
mod rotation;
mod webhook;

pub use http_helpers::{
    HostPort, MAX_REDIRECT_HOPS, RedirectHopState, ResponseRateHeaders, apply_redirect_hop,
    base_http_client_builder, extract_backoff_until, is_disallowed_ip, is_redirect_status,
    parse_ca_pem_bundle, parse_edge_refusal, parse_internal_url, resolve_redirect_url,
    simple_edge_error,
};
pub use oauth_bundle::{
    OAUTH_RENEWAL_MARGIN_SECONDS, OAuthDeviceReply, OAuthProgress, OAuthProviderSpec,
    OAuthTokenBundle, ResolvedEdgeCred, SavedOAuthCiphertext, is_refreshable_auth_error,
    is_valid_oauth_client_id, is_valid_public_device_client_id, oauth_provider_spec,
    oauth_registration_error, oauth_start_error, resolve_ciphertext_credential,
};
pub use oauth_reply::{
    OAuthTokenReply, decode_oauth_refresh_response, map_oauth_refresh_egress_err,
};
pub use rotation::{
    CredentialRotationStore, OAUTH_REFRESH_REQUIRED_CODE, ROUTE_REFRESH_OAUTH, RefreshOAuthRequest,
    RefreshOAuthResponse, RotatedCiphertextUpdate, RotationFuture, StoredCiphertext,
    build_refresh_request, derive_scope_key, expired_oauth_refusal, is_oauth_refresh_required,
    oauth_ciphertext_fields, rejected_oauth_refusal, with_updated_ciphertext,
};
pub use webhook::{
    ProvisionWebhookSecretRequest, ProvisionWebhookSecretResponse, VerifyWebhookNudgeRequest,
    VerifyWebhookNudgeResponse,
};

use std::collections::BTreeMap;
use std::fmt;

use base64::{Engine, engine::general_purpose::STANDARD};
use checklist_integration_core::{
    ChangedItemsPage, CredentialKind, DownloadedAttachment, ExternalAction, ExternalActionReceipt,
    ExternalAttachmentRef, ExternalItem, ExternalScope, IntegrationReasonCode, LinkCursorState,
    LinkFilterConfig, ScopePage, ValidatedAccount,
};
use serde::{Deserialize, Serialize};
use time::{OffsetDateTime, serde::rfc3339::option as opt_rfc3339};
use uuid::Uuid;

use crate::error::EdgeError;

pub const ROUTE_HEALTH: &str = "/internal/integration-edge/health";
pub const ROUTE_METRICS: &str = "/internal/integration-edge/metrics";
pub const ROUTE_STAGE_CREDENTIAL: &str = "/internal/integration-edge/stage-credential";
pub const ROUTE_CONSUME_HANDLE: &str = "/internal/integration-edge/consume-handle";
pub const ROUTE_EXECUTE: &str = "/internal/integration-edge/execute";
pub const ROUTE_WEBHOOK_SECRET_PROVISION: &str =
    "/internal/integration-edge/webhook-secret/provision";
pub const ROUTE_WEBHOOK_VERIFY: &str = "/internal/integration-edge/webhook-verify";
pub const ROUTE_HEALTH_LIVE: &str = "/health/live";
pub const ROUTE_HEALTH_READY: &str = "/health/ready";
pub const ATTACHMENT_SHA256_HEADER: &str = "x-checklist-attachment-sha256";
pub const ATTACHMENT_MEDIA_TYPE_HEADER: &str = "x-checklist-attachment-media-type";

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct EdgeHealthResponse {
    pub status: String,
    pub server_id: Uuid,
    pub store_incarnation: Uuid,
    pub active_key_version: i16,
    pub registered_providers: Vec<String>,
    pub ready: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StageMethodKind {
    Token,
    AppFlowCode,
    OauthStart,
    OauthPoll,
}

macro_rules! redacted_debug {
    ($($ty:ty => $label:literal),+ $(,)?) => {
        $(
            impl fmt::Debug for $ty {
                fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.write_str($label)
                }
            }
        )+
    };
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StageCredentialRequest {
    pub correlation_id: String,
    pub caller_principal: String,
    pub provider_id: String,
    pub method_kind: StageMethodKind,
    pub credential_kind: CredentialKind,
    pub secret_payload: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "opt_rfc3339")]
    pub expires_at: Option<OffsetDateTime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_oauth_client_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_oauth_ciphertext: Option<SavedOAuthCiphertext>,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct StageCredentialResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth: Option<OAuthProgress>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub editable_client_id: Option<bool>,
    pub credential_handle: String,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_display: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_url: Option<String>,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConsumeHandleRequest {
    pub correlation_id: String,
    pub caller_principal: String,
    pub provider_id: String,
    pub connection_id: String,
    pub credential_handle: String,
}

redacted_debug!(
    SavedOAuthCiphertext => "SavedOAuthCiphertext([REDACTED])",
    StageCredentialRequest => "StageCredentialRequest([REDACTED])",
    OAuthProgress => "OAuthProgress([REDACTED])",
    StageCredentialResponse => "StageCredentialResponse([REDACTED])",
    ConsumeHandleRequest => "ConsumeHandleRequest([REDACTED])",
);

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ConsumeHandleResponse {
    pub credential_ciphertext_b64: String,
    pub credential_key_version: i16,
    pub credential_kind: CredentialKind,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "opt_rfc3339")]
    pub expires_at: Option<OffsetDateTime>,
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_client_id: Option<String>,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "storage", rename_all = "snake_case")]
pub enum EdgeCredentialInput {
    Ciphertext {
        connection_id: String,
        credential_kind: CredentialKind,
        ciphertext_b64: String,
        key_version: i16,
        host: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account_hint: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none", with = "opt_rfc3339")]
        expires_at: Option<OffsetDateTime>,
    },
    VaultReference {
        vault_secret_name: String,
        host: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account_hint: Option<String>,
    },
}

impl fmt::Debug for EdgeCredentialInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ciphertext { connection_id, .. } => write!(f, "Ciphertext({connection_id:?})"),
            Self::VaultReference { host, .. } => write!(f, "VaultReference({host:?}, [REDACTED])"),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum ManagedAttachmentTarget {
    PresignedUpload {
        upload_url: String,
        #[serde(default)]
        headers: BTreeMap<String, String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bucket: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<String>,
    },
    /// Return bounded attachment bytes directly in the authenticated bridge response
    /// so `checklist-server` persists them into managed object storage.
    BridgeResponse,
    BoundedDigestOnly,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum EdgeOperation {
    ValidateCredential,
    ListScopes {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        query: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<String>,
        limit: u32,
    },
    DiscoverScopes(checklist_integration_core::source::ScopeDiscovery),
    ListChangedItems {
        scope: ExternalScope,
        cursor: LinkCursorState,
        filters: LinkFilterConfig,
        limit: u32,
    },
    FetchItemFull {
        scope: ExternalScope,
        external_id: String,
    },
    DownloadAttachment {
        scope: ExternalScope,
        attachment: ExternalAttachmentRef,
        max_bytes: u64,
        destination: ManagedAttachmentTarget,
        #[serde(default)]
        use_egress_stream: bool,
    },
    ApplyAction {
        scope: ExternalScope,
        external_id: String,
        action: ExternalAction,
    },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EdgeExecuteRequest {
    pub correlation_id: String,
    pub provider_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_key: Option<String>,
    pub credential: EdgeCredentialInput,
    pub operation: EdgeOperation,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", content = "data", rename_all = "snake_case")]
pub enum EdgeOperationResult {
    ValidateCredential(ValidatedAccount),
    ListScopes(ScopePage),
    ListChangedItems(ChangedItemsPage),
    FetchItemFull(Box<ExternalItem>),
    DownloadAttachment(DownloadedAttachment),
    ApplyAction(ExternalActionReceipt),
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct EdgeExecuteResponse {
    pub correlation_id: String,
    pub provider_id: String,
    pub result: EdgeOperationResult,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct EdgeErrorBody {
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<IntegrationReasonCode>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing_permissions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "opt_rfc3339")]
    pub retry_after_at: Option<OffsetDateTime>,
    pub message: String,
    pub correlation_id: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct EdgeErrorEnvelope {
    pub error: EdgeErrorBody,
}

/// Encode opaque AEAD ciphertext bytes as standard base64 for JSON wire transport.
pub fn encode_ciphertext_b64(bytes: &[u8]) -> String {
    STANDARD.encode(bytes)
}

/// Decode opaque AEAD ciphertext bytes from base64 wire transport.
pub fn decode_ciphertext_b64(encoded: &str) -> Result<Vec<u8>, EdgeError> {
    STANDARD
        .decode(encoded)
        .map_err(|_| EdgeError::BadRequest("invalid base64 ciphertext"))
}
