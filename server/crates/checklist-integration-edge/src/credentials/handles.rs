//! Single-use, 5-minute TTL credential staging handles bound to caller and provider (§7.1).

use std::collections::HashMap;
use std::sync::Mutex;

use checklist_domain::identity::encode_secret;
use checklist_integration_core::CredentialKind;
use ring::rand::{SecureRandom, SystemRandom};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::credentials::{CredentialAad, EncryptedCredential, IntegrationKeyRing, SecretString};
use crate::error::EdgeError;

/// Single-use staged credential handle lifetime: 5 minutes (§7.1).
pub const HANDLE_TTL_SECONDS: i64 = 300;
const MAX_ACTIVE_HANDLES: usize = 1024;
const HANDLE_PREFIX: &str = "ih_";

/// Identity scope binding a staged handle so another caller or provider cannot consume it (§7.1).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HandleBinding {
    pub server_id: Uuid,
    pub store_incarnation: Uuid,
    pub caller_principal: String,
    pub provider_id: String,
}

/// Secret payload staged into memory (immediately AEAD-sealed until consumed).
pub struct StagedSecretInput {
    pub credential_kind: CredentialKind,
    pub secret: SecretString,
    pub host: String,
    pub account_hint: Option<String>,
    pub expires_at: Option<OffsetDateTime>,
}

/// Receipt emitted to `checklist-server` after staging a credential (§7.1).
#[derive(Clone, Eq, PartialEq)]
pub struct StagedHandleReceipt {
    pub handle: String,
    pub expires_at: OffsetDateTime,
}

/// Parameters for atomically consuming a staged handle and re-sealing for a connection.
pub struct ConsumeHandleInput<'a> {
    pub binding: HandleBinding,
    pub connection_id: &'a str,
    pub handle: &'a str,
}

/// Final AEAD ciphertext and metadata returned upon consuming a valid handle.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConsumedCredential {
    pub encrypted: EncryptedCredential,
    pub credential_kind: CredentialKind,
    pub host: String,
    pub account_hint: Option<String>,
    pub expires_at: Option<OffsetDateTime>,
}

struct StagedRecord {
    binding: HandleBinding,
    sealed_staging: EncryptedCredential,
    credential_kind: CredentialKind,
    host: String,
    account_hint: Option<String>,
    credential_expires_at: Option<OffsetDateTime>,
    handle_expires_at: OffsetDateTime,
}

/// In-memory store of single-use credential handles (encrypted at rest in RAM, swept on expiry).
#[derive(Default)]
pub struct CredentialHandleStore {
    entries: Mutex<HashMap<String, StagedRecord>>,
}

impl CredentialHandleStore {
    /// Create a fresh empty handle store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Stage a secret by sealing it under `keys` and minting an opaque single-use handle.
    pub fn stage(
        &self,
        keys: &IntegrationKeyRing,
        binding: HandleBinding,
        input: StagedSecretInput,
        now: OffsetDateTime,
    ) -> Result<StagedHandleReceipt, EdgeError> {
        if binding.caller_principal.trim().is_empty() || binding.provider_id.trim().is_empty() {
            return Err(EdgeError::BadRequest(
                "handle binding requires caller_principal and provider_id",
            ));
        }
        if input.host.trim().is_empty() {
            return Err(EdgeError::BadRequest("credential host must not be empty"));
        }
        let handle = generate_handle()?;
        let staging_id = format!("stage:{}:{handle}", binding.caller_principal);
        let staging_aad = binding_aad(&binding, &staging_id);
        let sealed_staging = keys.encrypt(&staging_aad, input.secret.expose().as_bytes())?;
        let handle_expires_at = now + Duration::seconds(HANDLE_TTL_SECONDS);
        let record = StagedRecord {
            binding,
            sealed_staging,
            credential_kind: input.credential_kind,
            host: input.host,
            account_hint: input.account_hint,
            credential_expires_at: input.expires_at,
            handle_expires_at,
        };
        let mut guard = self
            .entries
            .lock()
            .map_err(|_| EdgeError::Internal("handle store lock poisoned"))?;
        guard.retain(|_, r| now <= r.handle_expires_at);
        if guard.len() >= MAX_ACTIVE_HANDLES {
            return Err(EdgeError::HandleCapacityExceeded);
        }
        guard.insert(handle.clone(), record);
        Ok(StagedHandleReceipt {
            handle,
            expires_at: handle_expires_at,
        })
    }

    /// Atomically consume a valid handle bound to `(server_id, store_incarnation, caller, provider)`
    /// and re-seal the credential bound to `connection_id`.
    pub fn consume(
        &self,
        keys: &IntegrationKeyRing,
        input: &ConsumeHandleInput<'_>,
        now: OffsetDateTime,
    ) -> Result<ConsumedCredential, EdgeError> {
        if input.connection_id.trim().is_empty() || !input.handle.starts_with(HANDLE_PREFIX) {
            return Err(EdgeError::CredentialHandleInvalid);
        }
        let record = self.take_verified_record(&input.binding, input.handle, now)?;
        let staging_id = format!("stage:{}:{}", record.binding.caller_principal, input.handle);
        let plaintext = keys.decrypt(
            &binding_aad(&record.binding, &staging_id),
            &record.sealed_staging.ciphertext,
        )?;
        let encrypted = keys.encrypt(
            &binding_aad(&input.binding, input.connection_id),
            plaintext.expose().as_bytes(),
        )?;
        drop(plaintext);
        Ok(ConsumedCredential {
            encrypted,
            credential_kind: record.credential_kind,
            host: record.host,
            account_hint: record.account_hint,
            expires_at: record.credential_expires_at,
        })
    }

    fn take_verified_record(
        &self,
        binding: &HandleBinding,
        handle: &str,
        now: OffsetDateTime,
    ) -> Result<StagedRecord, EdgeError> {
        let mut guard = self
            .entries
            .lock()
            .map_err(|_| EdgeError::Internal("handle store lock poisoned"))?;
        guard.retain(|_, r| now <= r.handle_expires_at);
        if guard.get(handle).is_none_or(|r| r.binding != *binding) {
            return Err(EdgeError::CredentialHandleInvalid);
        }
        guard
            .remove(handle)
            .ok_or(EdgeError::CredentialHandleInvalid)
    }
}

fn binding_aad<'a>(binding: &'a HandleBinding, connection_id: &'a str) -> CredentialAad<'a> {
    CredentialAad {
        server_id: binding.server_id,
        store_incarnation: binding.store_incarnation,
        connection_id,
        provider_id: &binding.provider_id,
    }
}

fn generate_handle() -> Result<String, EdgeError> {
    let mut entropy = [0u8; 32];
    SystemRandom::new()
        .fill(&mut entropy)
        .map_err(|_| EdgeError::Internal("system RNG unavailable"))?;
    Ok(format!("{HANDLE_PREFIX}{}", encode_secret(&entropy)))
}
