//! Public OAuth device-flow client ID resolution and saved-ciphertext fallback (`CL-1041`).
use super::EdgeService;
use crate::credentials::{CredentialAad, OAuthTokenBundle};
use crate::error::EdgeError;
use crate::protocol::{
    SavedOAuthCiphertext, StageCredentialRequest, decode_ciphertext_b64,
    is_valid_public_device_client_id,
};

type Result<T> = std::result::Result<T, EdgeError>;

pub(super) enum StartClient {
    Env(String),
    Saved(String),
    Supplied(String),
}
impl StartClient {
    pub(super) fn id(&self) -> &str {
        match self {
            Self::Env(id) | Self::Saved(id) | Self::Supplied(id) => id,
        }
    }
    pub(super) fn is_saved(&self) -> bool {
        matches!(self, Self::Saved(_))
    }
}

impl EdgeService {
    pub(super) fn resolve_start_client(
        &self,
        provider: &str,
        req: &StageCredentialRequest,
    ) -> Result<Option<StartClient>> {
        let cfg = self.oauth.configured_client(provider);
        if req.secret_payload == "start" {
            return self.resolve_default_start_client(provider, req, cfg);
        }
        let supplied = req
            .secret_payload
            .strip_prefix("start:")
            .filter(|id| is_valid_public_device_client_id(id));
        match (cfg, supplied) {
            (None, Some(id)) => Ok(Some(StartClient::Supplied(id.to_owned()))),
            _ => Err(EdgeError::BadRequest("invalid authorization start")),
        }
    }
    fn resolve_default_start_client(
        &self,
        provider: &str,
        req: &StageCredentialRequest,
        cfg: Option<&str>,
    ) -> Result<Option<StartClient>> {
        if let Some(id) = cfg {
            return Ok(Some(StartClient::Env(id.to_owned())));
        }
        if let Some(saved) = req.saved_oauth_client_id.as_deref() {
            return is_valid_public_device_client_id(saved)
                .then(|| Some(StartClient::Saved(saved.to_owned())))
                .ok_or(EdgeError::BadRequest("invalid saved oauth client id"));
        }
        Ok(req
            .saved_oauth_ciphertext
            .as_ref()
            .and_then(|ct| self.extract_saved_oauth_client_id(provider, ct))
            .map(StartClient::Saved))
    }
    fn extract_saved_oauth_client_id(
        &self,
        provider: &str,
        saved: &SavedOAuthCiphertext,
    ) -> Option<String> {
        let ct = (!saved.connection_id.trim().is_empty())
            .then(|| decode_ciphertext_b64(&saved.ciphertext_b64).ok())
            .flatten()
            .filter(|b| b.first().copied().map(i16::from) == Some(saved.key_version))?;
        let aad = CredentialAad {
            server_id: self.server_id,
            store_incarnation: self.store_incarnation,
            connection_id: &saved.connection_id,
            provider_id: provider,
        };
        let secret = self.key_ring.decrypt(&aad, &ct).ok()?;
        let bundle = OAuthTokenBundle::parse_or_legacy(secret.expose(), None).ok()?;
        bundle
            .client_id
            .as_deref()
            .filter(|id| is_valid_public_device_client_id(id))
            .map(str::to_owned)
    }
}
