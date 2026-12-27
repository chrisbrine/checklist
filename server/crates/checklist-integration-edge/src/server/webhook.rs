//! Per-link webhook secret provisioning and HMAC verification on `EdgeService` (`CL-754`).

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use checklist_integration_core::{IntegrationRefusalCode, SourceError};
use ring::rand::{SecureRandom, SystemRandom};

use super::EdgeService;
use crate::auth::zeroize_bytes;
use crate::credentials::{CredentialAad, SecretString};
use crate::error::EdgeError;
use crate::protocol::{
    ProvisionWebhookSecretRequest, ProvisionWebhookSecretResponse, VerifyWebhookNudgeRequest,
    VerifyWebhookNudgeResponse, decode_ciphertext_b64, encode_ciphertext_b64,
};

impl EdgeService {
    pub fn provision_webhook_secret(
        &self,
        req: ProvisionWebhookSecretRequest,
    ) -> Result<ProvisionWebhookSecretResponse, EdgeError> {
        self.require_webhook_provider(&req.provider_id, &req.link_id)?;
        let mut entropy = [0u8; 32];
        SystemRandom::new()
            .fill(&mut entropy)
            .map_err(|_| EdgeError::CredentialEncryptFailed)?;
        let secret = SecretString::new(format!("whsec_{}", URL_SAFE_NO_PAD.encode(entropy)));
        zeroize_bytes(&mut entropy);
        let dom = format!("webhook:{}", req.link_id);
        let enc = self.key_ring.encrypt(
            &self.webhook_aad(&dom, &req.provider_id),
            secret.expose().as_bytes(),
        )?;
        Ok(ProvisionWebhookSecretResponse {
            webhook_secret: secret.expose().to_owned(),
            webhook_secret_ciphertext_b64: encode_ciphertext_b64(&enc.ciphertext),
            key_version: enc.key_version,
        })
    }

    pub fn verify_webhook_nudge(
        &self,
        req: VerifyWebhookNudgeRequest,
    ) -> Result<VerifyWebhookNudgeResponse, EdgeError> {
        self.require_webhook_provider(&req.provider_id, &req.link_id)?;
        let (ct, body) = (
            decode_ciphertext_b64(&req.webhook_secret_ciphertext_b64)?,
            decode_ciphertext_b64(&req.raw_body_b64)?,
        );
        let dom = format!("webhook:{}", req.link_id);
        let secret = self
            .key_ring
            .decrypt(&self.webhook_aad(&dom, &req.provider_id), &ct)
            .map_err(|_| EdgeError::Source(SourceError::WebhookSignatureInvalid))?;
        let nudge = self
            .registry
            .operational_source(&req.provider_id)?
            .parse_webhook_nudge(&req.headers, &body, secret.expose().as_bytes())?;
        Ok(VerifyWebhookNudgeResponse {
            verified: true,
            event: Some(nudge.event_kind),
            delivery_id: nudge.delivery_id,
        })
    }

    fn require_webhook_provider(&self, provider_id: &str, link_id: &str) -> Result<(), EdgeError> {
        if !self
            .registry
            .require_enabled(provider_id)?
            .capabilities
            .webhook_nudge
        {
            return Err(EdgeError::Refusal(
                IntegrationRefusalCode::IntegrationActionUnsupported,
            ));
        }
        let ok = !link_id.is_empty()
            && link_id.len() <= 128
            && link_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'));
        ok.then_some(())
            .ok_or(EdgeError::BadRequest("invalid webhook link_id"))
    }

    fn webhook_aad<'a>(&self, connection_id: &'a str, provider_id: &'a str) -> CredentialAad<'a> {
        CredentialAad {
            server_id: self.server_id,
            store_incarnation: self.store_incarnation,
            connection_id,
            provider_id,
        }
    }
}
