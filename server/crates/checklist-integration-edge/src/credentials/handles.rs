//! Single-use, 5-minute TTL credential staging handles bound to caller and provider (§7.1).
use std::{collections::HashMap, sync::Mutex};

use checklist_domain::identity::encode_secret;
use checklist_integration_core::CredentialKind;
use ring::rand::{SecureRandom, SystemRandom};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::credentials::{CredentialAad, EncryptedCredential, IntegrationKeyRing, SecretString};
use crate::error::EdgeError;

pub const HANDLE_TTL_SECONDS: i64 = 300;
const MAX_ACTIVE_HANDLES: usize = 1024;
const HANDLE_PREFIX: &str = "ih_";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HandleBinding {
    pub server_id: Uuid,
    pub store_incarnation: Uuid,
    pub caller_principal: String,
    pub provider_id: String,
}
pub struct StagedSecretInput {
    pub credential_kind: CredentialKind,
    pub secret: SecretString,
    pub host: String,
    pub account_hint: Option<String>,
    pub expires_at: Option<OffsetDateTime>,
    pub oauth_client_id: Option<String>,
}
#[derive(Clone, Eq, PartialEq)]
pub struct StagedHandleReceipt {
    pub handle: String,
    pub expires_at: OffsetDateTime,
}
pub struct ConsumeHandleInput<'a> {
    pub binding: HandleBinding,
    pub connection_id: &'a str,
    pub handle: &'a str,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConsumedCredential {
    pub encrypted: EncryptedCredential,
    pub credential_kind: CredentialKind,
    pub host: String,
    pub account_hint: Option<String>,
    pub expires_at: Option<OffsetDateTime>,
    pub oauth_client_id: Option<String>,
}
struct StagedRecord {
    binding: HandleBinding,
    sealed_staging: EncryptedCredential,
    credential_kind: CredentialKind,
    host: String,
    account_hint: Option<String>,
    credential_expires_at: Option<OffsetDateTime>,
    oauth_client_id: Option<String>,
    handle_expires_at: OffsetDateTime,
}
#[derive(Default)]
pub struct CredentialHandleStore {
    entries: Mutex<HashMap<String, StagedRecord>>,
}
impl CredentialHandleStore {
    pub fn new() -> Self {
        Self::default()
    }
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
        let sid = format!("stage:{}:{handle}", binding.caller_principal);
        let sealed = keys.encrypt(
            &binding_aad(&binding, &sid),
            input.secret.expose().as_bytes(),
        )?;
        let expires_at = now + Duration::seconds(HANDLE_TTL_SECONDS);
        let rec = StagedRecord {
            binding,
            sealed_staging: sealed,
            credential_kind: input.credential_kind,
            host: input.host,
            account_hint: input.account_hint,
            credential_expires_at: input.expires_at,
            oauth_client_id: input.oauth_client_id,
            handle_expires_at: expires_at,
        };
        let mut guard = self.lock_entries(now)?;
        if guard.len() >= MAX_ACTIVE_HANDLES {
            return Err(EdgeError::HandleCapacityExceeded);
        }
        guard.insert(handle.clone(), rec);
        Ok(StagedHandleReceipt { handle, expires_at })
    }
    pub fn consume(
        &self,
        keys: &IntegrationKeyRing,
        input: &ConsumeHandleInput<'_>,
        now: OffsetDateTime,
    ) -> Result<ConsumedCredential, EdgeError> {
        if input.connection_id.trim().is_empty() || !input.handle.starts_with(HANDLE_PREFIX) {
            return Err(EdgeError::CredentialHandleInvalid);
        }
        let rec = self.take_verified_record(&input.binding, input.handle, now)?;
        let sid = format!("stage:{}:{}", rec.binding.caller_principal, input.handle);
        let plain = keys.decrypt(
            &binding_aad(&rec.binding, &sid),
            &rec.sealed_staging.ciphertext,
        )?;
        let aad = binding_aad(&input.binding, input.connection_id);
        let encrypted = keys.encrypt(&aad, plain.expose().as_bytes())?;
        drop(plain);
        Ok(ConsumedCredential {
            encrypted,
            credential_kind: rec.credential_kind,
            host: rec.host,
            account_hint: rec.account_hint,
            expires_at: rec.credential_expires_at,
            oauth_client_id: rec.oauth_client_id,
        })
    }
    fn lock_entries(
        &self,
        now: OffsetDateTime,
    ) -> Result<std::sync::MutexGuard<'_, HashMap<String, StagedRecord>>, EdgeError> {
        let mut g = self
            .entries
            .lock()
            .map_err(|_| EdgeError::Internal("handle store lock poisoned"))?;
        g.retain(|_, r| now <= r.handle_expires_at);
        Ok(g)
    }
    fn take_verified_record(
        &self,
        binding: &HandleBinding,
        handle: &str,
        now: OffsetDateTime,
    ) -> Result<StagedRecord, EdgeError> {
        let mut g = self.lock_entries(now)?;
        if g.get(handle).is_none_or(|r| r.binding != *binding) {
            return Err(EdgeError::CredentialHandleInvalid);
        }
        g.remove(handle).ok_or(EdgeError::CredentialHandleInvalid)
    }
}
fn binding_aad<'a>(b: &'a HandleBinding, connection_id: &'a str) -> CredentialAad<'a> {
    CredentialAad {
        server_id: b.server_id,
        store_incarnation: b.store_incarnation,
        connection_id,
        provider_id: &b.provider_id,
    }
}
fn generate_handle() -> Result<String, EdgeError> {
    let mut entropy = [0u8; 32];
    SystemRandom::new()
        .fill(&mut entropy)
        .map_err(|_| EdgeError::Internal("system RNG unavailable"))?;
    Ok(format!("{HANDLE_PREFIX}{}", encode_secret(&entropy)))
}
