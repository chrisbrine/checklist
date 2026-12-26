//! Edge-exclusive credential custody: mode-0600 `integration_key_file`,
//! AES-256-GCM AEAD encryption/decryption and single-use credential handle staging (§7.1, §8.2).

mod aead;
mod handles;

use std::fmt;

use crate::auth::zeroize_bytes;

pub use aead::{CredentialAad, EncryptedCredential, IntegrationKeyRing};
pub use handles::{
    ConsumeHandleInput, ConsumedCredential, CredentialHandleStore, HANDLE_TTL_SECONDS,
    HandleBinding, StagedHandleReceipt, StagedSecretInput,
};

/// UTF-8 secret held strictly in edge memory, zeroized on drop and redacted in `Debug`.
#[derive(Clone, Eq, PartialEq)]
pub struct SecretString {
    bytes: Vec<u8>,
}

impl SecretString {
    /// Wrap a UTF-8 secret string in a zeroizing buffer.
    pub fn new(value: String) -> Self {
        Self {
            bytes: value.into_bytes(),
        }
    }

    /// Borrow the underlying secret string strictly inside edge execution paths.
    pub fn expose(&self) -> &str {
        // SAFETY: `SecretString` is only constructed from valid UTF-8 `String` values.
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
