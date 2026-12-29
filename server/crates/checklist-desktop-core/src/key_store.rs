//! Platform-generic owner device key and refresh credential storage contract.
//!
//! Native desktop shells (`apps/desktop`) implement `OwnerKeyStore` with OS-backed protection:
//! Secure Enclave + Keychain on macOS, CNG + DPAPI on Windows, and Secret Service / mode-0600
//! keyfile on Linux. `MemoryOwnerKeyStore` provides a deterministic P-256 ECDSA implementation
//! for unit tests and in-memory harnesses.

use crate::config::parse_pinned_origin;
use crate::error::{DesktopError, DesktopResult};
use checklist_client_transport::command::canonical_id;
use checklist_domain::identity::{
    Attestor, Digest, Envelope, PublicKey, Signature, decode_secret, identifier_valid,
};
use std::fmt;
use std::sync::Mutex;

/// Origin-bound owner refresh credentials stored outside page JavaScript.
#[derive(Clone, Eq, PartialEq)]
pub struct RefreshCredentials {
    origin: String,
    issuer_id: String,
    refresh_token: String,
}

impl RefreshCredentials {
    pub fn new(origin: &str, issuer_id: &str, refresh_token: &str) -> DesktopResult<Self> {
        let _ = parse_pinned_origin(origin)?;
        if !identifier_valid(issuer_id) {
            return Err(DesktopError::KeyStore("invalid owner issuer identifier"));
        }
        validate_owner_token("refresh", refresh_token)?;
        Ok(Self {
            origin: origin.to_owned(),
            issuer_id: issuer_id.to_owned(),
            refresh_token: refresh_token.to_owned(),
        })
    }

    pub fn origin(&self) -> &str {
        &self.origin
    }

    pub fn issuer_id(&self) -> &str {
        &self.issuer_id
    }

    pub fn refresh_token(&self) -> &str {
        &self.refresh_token
    }
}

impl fmt::Debug for RefreshCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RefreshCredentials")
            .field("origin", &self.origin)
            .field("issuer_id", &self.issuer_id)
            .field("refresh_token", &"<redacted>")
            .finish()
    }
}

/// Platform-neutral owner signing and refresh-credential boundary.
pub trait OwnerKeyStore: Send + Sync {
    /// Uncompressed 65-byte SEC1 P-256 public key for this device.
    fn public_key(&self) -> DesktopResult<PublicKey>;

    /// SHA-256 fingerprint of the uncompressed SEC1 P-256 public key.
    fn public_key_fingerprint(&self) -> DesktopResult<Digest>;

    /// Sign a canonical JCS challenge envelope with the device's P-256 ECDSA key.
    fn sign_envelope(&self, envelope: &Envelope) -> DesktopResult<Signature>;

    /// Load stored refresh credentials strictly matching `origin`.
    fn load_refresh_credentials(&self, origin: &str) -> DesktopResult<Option<RefreshCredentials>>;

    /// Atomically persist origin-bound refresh credentials.
    fn store_refresh_credentials(&self, credentials: RefreshCredentials) -> DesktopResult<()>;

    /// Clear any stored refresh credentials bound to `origin`.
    fn clear_refresh_credentials(&self, origin: &str) -> DesktopResult<()>;
}

/// Deterministic in-memory P-256 `OwnerKeyStore` backed by `checklist-domain::identity::Attestor`.
pub struct MemoryOwnerKeyStore {
    attestor: Attestor,
    credentials: Mutex<Option<RefreshCredentials>>,
}

impl MemoryOwnerKeyStore {
    pub fn generate() -> DesktopResult<Self> {
        let pkcs8 = Attestor::generate_key()
            .map_err(|_| DesktopError::KeyStore("owner key generation failed"))?;
        Self::from_pkcs8(&pkcs8)
    }

    pub fn from_pkcs8(pkcs8: &[u8]) -> DesktopResult<Self> {
        let attestor = Attestor::from_pkcs8(pkcs8)
            .map_err(|_| DesktopError::KeyStore("invalid PKCS#8 P-256 owner key"))?;
        Ok(Self {
            attestor,
            credentials: Mutex::new(None),
        })
    }
}

impl OwnerKeyStore for MemoryOwnerKeyStore {
    fn public_key(&self) -> DesktopResult<PublicKey> {
        Ok(self.attestor.public_key())
    }

    fn public_key_fingerprint(&self) -> DesktopResult<Digest> {
        Ok(self.attestor.fingerprint())
    }

    fn sign_envelope(&self, envelope: &Envelope) -> DesktopResult<Signature> {
        if envelope.v != 1 {
            return Err(DesktopError::InvalidProtocol(
                "unsupported owner signing envelope version",
            ));
        }
        let _ = parse_pinned_origin(&envelope.origin)?;
        self.attestor
            .sign_canonical(envelope)
            .map_err(|_| DesktopError::KeyStore("owner envelope signing failed"))
    }

    fn load_refresh_credentials(&self, origin: &str) -> DesktopResult<Option<RefreshCredentials>> {
        let _ = parse_pinned_origin(origin)?;
        let guard = self
            .credentials
            .lock()
            .map_err(|_| DesktopError::KeyStore("key store lock poisoned"))?;
        Ok(guard
            .as_ref()
            .filter(|creds| creds.origin() == origin)
            .cloned())
    }

    fn store_refresh_credentials(&self, credentials: RefreshCredentials) -> DesktopResult<()> {
        let _ = parse_pinned_origin(credentials.origin())?;
        let mut guard = self
            .credentials
            .lock()
            .map_err(|_| DesktopError::KeyStore("key store lock poisoned"))?;
        *guard = Some(credentials);
        Ok(())
    }

    fn clear_refresh_credentials(&self, origin: &str) -> DesktopResult<()> {
        let _ = parse_pinned_origin(origin)?;
        let mut guard = self
            .credentials
            .lock()
            .map_err(|_| DesktopError::KeyStore("key store lock poisoned"))?;
        if guard.as_ref().is_some_and(|creds| creds.origin() == origin) {
            *guard = None;
        }
        Ok(())
    }
}

pub(crate) fn validate_owner_token(expected_kind: &str, token: &str) -> DesktopResult<()> {
    let invalid = DesktopError::KeyStore("invalid owner token format");
    let mut parts = token.split('.');
    if parts.next() != Some("owner") || parts.next() != Some(expected_kind) {
        return Err(invalid);
    }
    let id = parts.next().ok_or_else(|| invalid.clone())?;
    canonical_id(id).map_err(|_| invalid.clone())?;
    let secret = parts.next().ok_or_else(|| invalid.clone())?;
    decode_secret::<32>(secret).map_err(|_| invalid.clone())?;
    if parts.next().is_some() {
        return Err(invalid);
    }
    Ok(())
}
