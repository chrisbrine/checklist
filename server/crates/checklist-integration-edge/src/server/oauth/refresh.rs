//! Secret-free `grant_type=refresh_token` rotation strictly inside `checklist-integration-edge`.
use checklist_integration_core::{CredentialKind, IntegrationProviderManifest};
use time::OffsetDateTime;
use zeroize::Zeroizing;

use crate::credentials::CredentialAad;
use crate::error::EdgeError;
use crate::protocol::{
    OAuthTokenBundle, RefreshOAuthRequest, RefreshOAuthResponse, decode_ciphertext_b64,
    decode_oauth_refresh_response, encode_ciphertext_b64, is_valid_public_device_client_id,
    map_oauth_refresh_egress_err, oauth_provider_spec,
};
use crate::server::EdgeService;

impl EdgeService {
    pub async fn refresh_oauth(
        &self,
        req: RefreshOAuthRequest,
    ) -> Result<RefreshOAuthResponse, EdgeError> {
        let manifest = self.validate_refresh_target(&req)?;
        let spec = oauth_provider_spec(&manifest.id)?;
        let aad = CredentialAad {
            server_id: self.server_id,
            store_incarnation: self.store_incarnation,
            connection_id: &req.connection_id,
            provider_id: &req.provider_id,
        };
        let bundle = self.decrypt_refresh_bundle(&aad, &req)?;
        let (refresh_token, client_id) =
            bundle.refresh_inputs(self.oauth.configured_client(&manifest.id))?;
        let form = [
            ("client_id", client_id),
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
        ];
        let resp = self
            .oauth_post_raw(manifest, &req.correlation_id, spec.token, &form)
            .await
            .map_err(map_oauth_refresh_egress_err)?;
        let body = Zeroizing::new(resp.body);
        let reset = manifest.rate_limit_hints.reset_header.as_deref();
        let updated = decode_oauth_refresh_response(
            (resp.status, &resp.headers, &body),
            (&manifest.id, reset, client_id),
            &bundle,
            OffsetDateTime::now_utc(),
        )?;
        let encoded = updated.encode_json()?;
        let encrypted = self.key_ring.encrypt(&aad, encoded.as_bytes())?;
        Ok(RefreshOAuthResponse {
            credential_ciphertext_b64: encode_ciphertext_b64(&encrypted.ciphertext),
            credential_key_version: encrypted.key_version,
            expires_at: updated.refresh_expires_at,
            oauth_client_id: is_valid_public_device_client_id(client_id)
                .then(|| client_id.to_owned()),
        })
    }

    fn validate_refresh_target(
        &self,
        req: &RefreshOAuthRequest,
    ) -> Result<&IntegrationProviderManifest, EdgeError> {
        let m = self.registry.require_enabled(&req.provider_id)?;
        if !m.credential_kinds.contains(&CredentialKind::OauthToken) {
            return Err(EdgeError::AppFlowUnsupported);
        }
        if req.connection_id.trim().is_empty() || !m.host_allowed(&req.host, Some(&req.host)) {
            return Err(EdgeError::BadRequest("invalid refresh connection or host"));
        }
        Ok(m)
    }

    fn decrypt_refresh_bundle(
        &self,
        aad: &CredentialAad<'_>,
        req: &RefreshOAuthRequest,
    ) -> Result<OAuthTokenBundle, EdgeError> {
        let ct = decode_ciphertext_b64(&req.ciphertext_b64)?;
        if ct.first().copied().map(i16::from) != Some(req.key_version) {
            return Err(EdgeError::CredentialDecryptFailed);
        }
        let secret = self.key_ring.decrypt(aad, &ct)?;
        OAuthTokenBundle::parse_or_legacy(secret.expose(), None)
    }
}
