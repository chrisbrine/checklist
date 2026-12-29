//! Webhook secret provisioning and nudge verification wire types.

use std::fmt;

use checklist_integration_core::WebhookHeaders;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProvisionWebhookSecretRequest {
    pub correlation_id: String,
    pub provider_id: String,
    pub link_id: String,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProvisionWebhookSecretResponse {
    pub webhook_secret: String,
    pub webhook_secret_ciphertext_b64: String,
    pub key_version: i16,
}

impl Drop for ProvisionWebhookSecretResponse {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.webhook_secret);
    }
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerifyWebhookNudgeRequest {
    pub correlation_id: String,
    pub provider_id: String,
    pub link_id: String,
    pub webhook_secret_ciphertext_b64: String,
    pub headers: WebhookHeaders,
    pub raw_body_b64: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct VerifyWebhookNudgeResponse {
    pub verified: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_id: Option<String>,
}

impl fmt::Debug for ProvisionWebhookSecretResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ProvisionWebhookSecretResponse([REDACTED])")
    }
}

impl fmt::Debug for VerifyWebhookNudgeRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("VerifyWebhookNudgeRequest([REDACTED])")
    }
}
