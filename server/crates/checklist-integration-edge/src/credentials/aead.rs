//! AES-256-GCM AEAD credential encryption and versioned `integration_key_file` loader (§8.2).

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use ring::{
    aead,
    rand::{SecureRandom, SystemRandom},
};
use uuid::Uuid;

use crate::auth::zeroize_bytes;
use crate::config::{MAX_SECRET_FILE_BYTES, read_private_file};
use crate::credentials::SecretString;
use crate::error::{EdgeError, KeyFileError};

const KEY_LEN: usize = 32;
const NONCE_LEN: usize = 12;
const TAG_LEN: usize = 16;
const MIN_WIRE_LEN: usize = 1 + NONCE_LEN + TAG_LEN;
const AAD_DOMAIN: &[u8] = b"checklist-integration-cred-v1";

/// Associated data cryptographically bound to every stored `credential_ciphertext` (§8.2).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CredentialAad<'a> {
    pub server_id: Uuid,
    pub store_incarnation: Uuid,
    pub connection_id: &'a str,
    pub provider_id: &'a str,
}

/// Encrypted credential blob and key version returned to `checklist-server` for PostgreSQL storage.
#[derive(Clone, Eq, PartialEq)]
pub struct EncryptedCredential {
    pub ciphertext: Vec<u8>,
    pub key_version: i16,
}

impl fmt::Debug for EncryptedCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "EncryptedCredential {{ key_version: {}, ciphertext_len: {} }}",
            self.key_version,
            self.ciphertext.len()
        )
    }
}

struct ZeroizingKey {
    bytes: [u8; KEY_LEN],
}

impl Drop for ZeroizingKey {
    fn drop(&mut self) {
        zeroize_bytes(&mut self.bytes);
    }
}

/// Versioned AES-256-GCM key ring loaded exclusively from `integration_key_file` inside the edge.
pub struct IntegrationKeyRing {
    keys: BTreeMap<u8, ZeroizingKey>,
    active_version: u8,
}

impl IntegrationKeyRing {
    /// Construct a key ring holding a single key version (`1..=255`).
    pub fn from_single_key(version: u8, key: [u8; KEY_LEN]) -> Result<Self, KeyFileError> {
        if version == 0 {
            return Err(KeyFileError::InvalidFormat);
        }
        let mut keys = BTreeMap::new();
        keys.insert(version, ZeroizingKey { bytes: key });
        Ok(Self {
            keys,
            active_version: version,
        })
    }

    /// Load versioned keys from a mode-0600 `integration_key_file`.
    pub fn load_file(path: &Path) -> Result<Self, KeyFileError> {
        let mut raw = read_private_file(path, MAX_SECRET_FILE_BYTES)?;
        let parsed = parse_key_material(&raw);
        zeroize_bytes(&mut raw);
        parsed
    }

    /// Active key version used for newly encrypted credentials (`1..=255`).
    pub fn active_version(&self) -> i16 {
        i16::from(self.active_version)
    }

    /// Seal plaintext bytes with AES-256-GCM, a fresh 96-bit random nonce and bound AAD.
    pub fn encrypt(
        &self,
        aad: &CredentialAad<'_>,
        plaintext: &[u8],
    ) -> Result<EncryptedCredential, EdgeError> {
        if plaintext.is_empty() {
            return Err(EdgeError::BadRequest("credential secret must not be empty"));
        }
        let key = self
            .keys
            .get(&self.active_version)
            .ok_or(EdgeError::CredentialEncryptFailed)?;
        let mut nonce = [0u8; NONCE_LEN];
        SystemRandom::new()
            .fill(&mut nonce)
            .map_err(|_| EdgeError::CredentialEncryptFailed)?;
        let cipher = open_cipher(&key.bytes, EdgeError::CredentialEncryptFailed)?;
        let aad_bytes = encode_aad(self.active_version, aad);
        let mut buffer = Vec::with_capacity(plaintext.len() + TAG_LEN);
        buffer.extend_from_slice(plaintext);
        cipher
            .seal_in_place_append_tag(
                aead::Nonce::assume_unique_for_key(nonce),
                aead::Aad::from(aad_bytes.as_slice()),
                &mut buffer,
            )
            .map_err(|_| EdgeError::CredentialEncryptFailed)?;
        let mut wire = Vec::with_capacity(1 + NONCE_LEN + buffer.len());
        wire.push(self.active_version);
        wire.extend_from_slice(&nonce);
        wire.extend_from_slice(&buffer);
        Ok(EncryptedCredential {
            ciphertext: wire,
            key_version: i16::from(self.active_version),
        })
    }

    /// Authenticate and decrypt `ciphertext` against exact bound AAD into a zeroizing `SecretString`.
    pub fn decrypt(
        &self,
        aad: &CredentialAad<'_>,
        ciphertext: &[u8],
    ) -> Result<SecretString, EdgeError> {
        if ciphertext.len() < MIN_WIRE_LEN {
            return Err(EdgeError::CredentialDecryptFailed);
        }
        let version = ciphertext[0];
        let key = self
            .keys
            .get(&version)
            .ok_or(EdgeError::CredentialDecryptFailed)?;
        let nonce = aead::Nonce::try_assume_unique_for_key(&ciphertext[1..1 + NONCE_LEN])
            .map_err(|_| EdgeError::CredentialDecryptFailed)?;
        let cipher = open_cipher(&key.bytes, EdgeError::CredentialDecryptFailed)?;
        let aad_bytes = encode_aad(version, aad);
        let mut buf = ciphertext[1 + NONCE_LEN..].to_vec();
        let plain_len =
            match cipher.open_in_place(nonce, aead::Aad::from(aad_bytes.as_slice()), &mut buf) {
                Ok(plain) => plain.len(),
                Err(_) => {
                    zeroize_bytes(&mut buf);
                    return Err(EdgeError::CredentialDecryptFailed);
                }
            };
        let utf8 = std::str::from_utf8(&buf[..plain_len])
            .map(str::to_owned)
            .map_err(|_| EdgeError::CredentialDecryptFailed);
        zeroize_bytes(&mut buf);
        Ok(SecretString::new(utf8?))
    }
}

fn open_cipher(key_bytes: &[u8; KEY_LEN], err: EdgeError) -> Result<aead::LessSafeKey, EdgeError> {
    aead::UnboundKey::new(&aead::AES_256_GCM, key_bytes)
        .map(aead::LessSafeKey::new)
        .map_err(|_| err)
}

impl fmt::Debug for IntegrationKeyRing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "IntegrationKeyRing {{ active_version: {}, count: {} }}",
            self.active_version,
            self.keys.len()
        )
    }
}

fn parse_key_material(raw: &[u8]) -> Result<IntegrationKeyRing, KeyFileError> {
    if raw.len() == KEY_LEN {
        let mut key = [0u8; KEY_LEN];
        key.copy_from_slice(raw);
        return IntegrationKeyRing::from_single_key(1, key);
    }
    let text = std::str::from_utf8(raw).map_err(|_| KeyFileError::InvalidFormat)?;
    let mut keys = BTreeMap::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let (version, key_bytes) = parse_key_line(trimmed)?;
        if keys
            .insert(version, ZeroizingKey { bytes: key_bytes })
            .is_some()
        {
            return Err(KeyFileError::DuplicateVersion(version));
        }
    }
    let active_version = *keys.keys().next_back().ok_or(KeyFileError::EmptyKeyRing)?;
    Ok(IntegrationKeyRing {
        keys,
        active_version,
    })
}

fn parse_key_line(line: &str) -> Result<(u8, [u8; KEY_LEN]), KeyFileError> {
    let (version, encoded) = match line.split_once(':') {
        Some((ver_str, value)) => (parse_version(ver_str)?, value.trim()),
        None => (1, line),
    };
    let key = decode_32_byte_key(encoded)?;
    Ok((version, key))
}

fn parse_version(raw: &str) -> Result<u8, KeyFileError> {
    let digits = raw.trim().strip_prefix('v').unwrap_or(raw.trim());
    let version: u8 = digits.parse().map_err(|_| KeyFileError::InvalidFormat)?;
    if version == 0 {
        return Err(KeyFileError::InvalidFormat);
    }
    Ok(version)
}

fn decode_32_byte_key(encoded: &str) -> Result<[u8; KEY_LEN], KeyFileError> {
    let mut decoded = URL_SAFE_NO_PAD
        .decode(encoded)
        .or_else(|_| STANDARD.decode(encoded))
        .map_err(|_| KeyFileError::InvalidFormat)?;
    if decoded.len() != KEY_LEN {
        zeroize_bytes(&mut decoded);
        return Err(KeyFileError::InvalidFormat);
    }
    let mut out = [0u8; KEY_LEN];
    out.copy_from_slice(&decoded);
    zeroize_bytes(&mut decoded);
    Ok(out)
}

fn encode_aad(version: u8, aad: &CredentialAad<'_>) -> Vec<u8> {
    let server = aad.server_id.to_string();
    let incarnation = aad.store_incarnation.to_string();
    let mut out = Vec::with_capacity(
        AAD_DOMAIN.len()
            + 1
            + 16
            + server.len()
            + incarnation.len()
            + aad.connection_id.len()
            + aad.provider_id.len(),
    );
    out.extend_from_slice(AAD_DOMAIN);
    out.push(version);
    push_len_prefixed(&mut out, server.as_bytes());
    push_len_prefixed(&mut out, incarnation.as_bytes());
    push_len_prefixed(&mut out, aad.connection_id.as_bytes());
    push_len_prefixed(&mut out, aad.provider_id.as_bytes());
    out
}

fn push_len_prefixed(buf: &mut Vec<u8>, slice: &[u8]) {
    let len = u32::try_from(slice.len()).unwrap_or(u32::MAX);
    buf.extend_from_slice(&len.to_be_bytes());
    buf.extend_from_slice(slice);
}
