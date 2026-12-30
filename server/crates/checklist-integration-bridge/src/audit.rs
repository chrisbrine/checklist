//! Fixed §8.4 allowlisted audit labels and structured audit record for the integration edge.

/// Fixed allowlisted HTTP route labels (§8.4).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EdgeRouteLabel {
    Health,
    HealthLive,
    HealthReady,
    StageCredential,
    ConsumeHandle,
    Execute,
    RefreshOAuth,
    WebhookSecretProvision,
    WebhookVerify,
    Metrics,
    Unknown,
}

impl EdgeRouteLabel {
    pub const fn as_str(self) -> &'static str {
        const LABELS: [&str; 11] = [
            "internal_health",
            "health_live",
            "health_ready",
            "stage_credential",
            "consume_handle",
            "execute",
            "refresh_oauth",
            "webhook_secret_provision",
            "webhook_verify",
            "internal_metrics",
            "unknown_route",
        ];
        LABELS[self as usize]
    }
}

/// Fixed allowlisted operation labels (§8.4).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EdgeOperationLabel {
    None,
    StageToken,
    StageAppFlowCode,
    ConsumeHandle,
    ValidateCredential,
    ListScopes,
    ListChangedItems,
    FetchItemFull,
    DownloadAttachment,
    ApplyAction,
    RefreshOAuth,
    ProvisionWebhookSecret,
    VerifyWebhookNudge,
    OutboundHttp,
    VaultResolve,
}

impl EdgeOperationLabel {
    pub const fn as_str(self) -> &'static str {
        const LABELS: [&str; 15] = [
            "none",
            "stage_token",
            "stage_app_flow_code",
            "consume_handle",
            "validate_credential",
            "list_scopes",
            "list_changed_items",
            "fetch_item_full",
            "download_attachment",
            "apply_action",
            "refresh_oauth",
            "provision_webhook_secret",
            "verify_webhook_nudge",
            "outbound_http",
            "vault_resolve",
        ];
        LABELS[self as usize]
    }
}

/// Sanitized structured audit record containing ONLY §8.4 allowlisted fields.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EdgeAuditRecord {
    pub route: EdgeRouteLabel,
    pub operation: EdgeOperationLabel,
    pub provider_id: String,
    pub status: u16,
    pub duration_ms: u64,
    pub bytes: u64,
    pub reason_code: &'static str,
    pub correlation_id: String,
}
