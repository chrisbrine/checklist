//! Edge-exclusive credential custody: AES-256-GCM AEAD and single-use handles (§7.1, §8.2).
mod aead;
mod handles;

use std::fmt;

use crate::auth::zeroize_bytes;
pub use crate::protocol::{OAUTH_RENEWAL_MARGIN_SECONDS, OAuthTokenBundle};
pub use aead::{CredentialAad, EncryptedCredential, IntegrationKeyRing};
pub use handles::{
    ConsumeHandleInput, ConsumedCredential, CredentialHandleStore, HANDLE_TTL_SECONDS,
    HandleBinding, StagedHandleReceipt, StagedSecretInput,
};
#[derive(Clone, Eq, PartialEq)]
pub struct SecretString {
    bytes: Vec<u8>,
}
impl SecretString {
    pub fn new(value: String) -> Self {
        Self {
            bytes: value.into_bytes(),
        }
    }
    pub fn expose(&self) -> &str {
        std::str::from_utf8(&self.bytes).expect("SecretString always holds valid UTF-8")
    }
}
impl Drop for SecretString {
    fn drop(&mut self) {
        zeroize_bytes(&mut self.bytes);
    }
}
impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretString([REDACTED])")
    }
}
