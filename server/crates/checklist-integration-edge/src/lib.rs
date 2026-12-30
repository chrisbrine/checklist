//! Separate `checklist-integration-edge` process holding external integration credentials (§7–§8).
pub mod auth;
pub mod catalog;
pub mod client;
pub mod config;
pub mod credentials;
pub mod egress;
use checklist_integration_bridge::error_mapping;
pub use checklist_integration_bridge::{error, metrics, protocol};
pub mod logging;
pub mod rate_limit;
pub mod server;
pub mod vault;
pub use auth::{BridgeSecret, EDGE_SIGNATURE_HEADER, EDGE_TIMESTAMP_HEADER, SignedRequestParts};
pub use checklist_integration_bridge::integration_store_rotation;
pub use client::{
    CredentialRotationStore, EdgeClientConfig, IntegrationEdgeClient, RotatedCiphertextUpdate,
    RotationFuture, StoredCiphertext,
};
pub use config::{
    CliArgs, EdgeConfig, MAX_PEM_FILE_BYTES, MAX_SECRET_FILE_BYTES, PinnedGiteaTarget, TlsPaths,
    VaultClientConfig, read_private_file, read_public_pem_file,
};
pub use credentials::{
    ConsumeHandleInput, ConsumedCredential, CredentialAad, CredentialHandleStore,
    EncryptedCredential, HANDLE_TTL_SECONDS, HandleBinding, IntegrationKeyRing,
    OAUTH_RENEWAL_MARGIN_SECONDS, OAuthTokenBundle, SecretString, StagedHandleReceipt,
    StagedSecretInput,
};
pub use egress::{
    CONNECT_TIMEOUT, DnsLookup, DnsLookupFuture, EgressConfig, EgressHttpClient, EgressRequest,
    EgressResponse, MAX_REDIRECT_HOPS, READ_TIMEOUT, SystemDnsLookup, is_disallowed_ip,
    validate_resolved_ip, validate_target_url,
};
pub use error::{EdgeClientError, EdgeError, EgressError, KeyFileError};
pub use logging::{
    EdgeAuditRecord, EdgeOperationLabel, EdgeRouteLabel, build_subscriber, emit_audit_log,
    init_subscriber, sanitize_correlation_id, sanitize_provider_id,
};
pub use protocol::{
    ATTACHMENT_MEDIA_TYPE_HEADER, ATTACHMENT_SHA256_HEADER, ConsumeHandleRequest,
    ConsumeHandleResponse, EdgeCredentialInput, EdgeErrorBody, EdgeErrorEnvelope,
    EdgeExecuteRequest, EdgeExecuteResponse, EdgeHealthResponse, EdgeOperation,
    EdgeOperationResult, ManagedAttachmentTarget, ProvisionWebhookSecretRequest,
    ProvisionWebhookSecretResponse, ROUTE_CONSUME_HANDLE, ROUTE_EXECUTE, ROUTE_HEALTH,
    ROUTE_HEALTH_LIVE, ROUTE_HEALTH_READY, ROUTE_METRICS, ROUTE_REFRESH_OAUTH,
    ROUTE_STAGE_CREDENTIAL, ROUTE_WEBHOOK_SECRET_PROVISION, ROUTE_WEBHOOK_VERIFY,
    RefreshOAuthRequest, RefreshOAuthResponse, SavedOAuthCiphertext, StageCredentialRequest,
    StageCredentialResponse, StageMethodKind, VerifyWebhookNudgeRequest,
    VerifyWebhookNudgeResponse, decode_ciphertext_b64, encode_ciphertext_b64,
};
pub use rate_limit::{
    MAX_CONCURRENT_PER_PROVIDER, RateLimitPermit, RateLimitScheduler, ResponseRateHeaders,
    extract_backoff_until, parse_reset_timestamp, parse_retry_after,
};
pub use server::{
    AppFlowExchangeContext, AppFlowExchangeResult, AppFlowExchanger, AppFlowFuture, EdgeService,
    EdgeServiceParts, JsonAppFlowExchanger, load_tls_config, serve_edge,
};
pub use vault::{FleetVaultClient, VaultFuture, VaultSecretResolver, validate_vault_secret_name};
