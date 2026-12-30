use super::{private::Directory, vault::Vault};
use anyhow::{Result, ensure};
use checklist_desktop_core::{
    DesktopError, DesktopResult, MemoryOwnerKeyStore, OwnerKeyStore, RefreshCredentials,
};
use checklist_domain::identity::{Attestor, Digest, Envelope, PublicKey, Signature};
use ring::{
    aead::{AES_256_GCM, LessSafeKey, UnboundKey},
    rand::{SecureRandom, SystemRandom},
};
use std::sync::Arc;
use zeroize::Zeroizing;

pub struct Keys {
    signer: MemoryOwnerKeyStore,
    origin: String,
    vault: Option<Vault>,
}

const BAD: DesktopError = DesktopError::KeyStore("private credentials unavailable");

impl Keys {
    pub fn open(dir: Arc<Directory>, origin: &str, isolated: bool) -> Result<(Self, LessSafeKey)> {
        let account = Digest::hash(origin.as_bytes()).to_string();
        let vault = if isolated && cfg!(target_os = "macos") {
            None
        } else {
            Some(Vault::open(dir, account, isolated)?)
        };
        let saved = vault
            .as_ref()
            .map(|v| v.get("owner-v1"))
            .transpose()?
            .flatten();
        let secret = match saved {
            Some(bytes) => Zeroizing::new(bytes),
            None => Self::generate(vault.as_ref())?,
        };
        ensure!(secret.len() > 32, "invalid device key");
        let (local, pkcs8) = secret.split_at(32);
        let cipher = UnboundKey::new(&AES_256_GCM, local).map_err(|_| BAD)?;
        let signer = MemoryOwnerKeyStore::from_pkcs8(pkcs8)?;
        Ok((
            Self {
                origin: origin.to_owned(),
                signer,
                vault,
            },
            LessSafeKey::new(cipher),
        ))
    }

    fn generate(vault: Option<&Vault>) -> Result<Zeroizing<Vec<u8>>> {
        let mut bytes = Zeroizing::new(vec![0; 32]);
        SystemRandom::new().fill(&mut bytes).map_err(|_| BAD)?;
        bytes.extend_from_slice(&Zeroizing::new(Attestor::generate_key()?));
        if let Some(v) = vault {
            v.put("owner-v1", &bytes)?
        }
        Ok(bytes)
    }

    fn persist(&self, bytes: &[u8]) -> DesktopResult<()> {
        if let Some(v) = &self.vault {
            v.put("refresh-v1", bytes).map_err(|_| BAD)?
        }
        Ok(())
    }
}

impl OwnerKeyStore for Keys {
    fn public_key(&self) -> DesktopResult<PublicKey> {
        self.signer.public_key()
    }
    fn public_key_fingerprint(&self) -> DesktopResult<Digest> {
        self.signer.public_key_fingerprint()
    }
    fn sign_envelope(&self, e: &Envelope) -> DesktopResult<Signature> {
        if e.origin != self.origin {
            return Err(BAD);
        }
        self.signer.sign_envelope(e)
    }
    fn load_refresh_credentials(&self, origin: &str) -> DesktopResult<Option<RefreshCredentials>> {
        if origin != self.origin {
            return Ok(None);
        }
        let Some(vault) = &self.vault else {
            return self.signer.load_refresh_credentials(origin);
        };
        let Some(bytes) = vault.get("refresh-v1").map_err(|_| BAD)? else {
            return Ok(None);
        };
        let raw = Zeroizing::new(bytes);
        if *raw == b"null"[..] {
            return Ok(None);
        }
        let (pinned, issuer, token): (&str, &str, &str) =
            serde_json::from_slice(&raw).map_err(|_| BAD)?;
        if pinned != origin {
            return Err(BAD);
        }
        RefreshCredentials::new(origin, issuer, token).map(Some)
    }
    fn store_refresh_credentials(&self, c: RefreshCredentials) -> DesktopResult<()> {
        if c.origin() != self.origin {
            return Err(BAD);
        }
        let bytes =
            serde_json::to_vec(&(c.origin(), c.issuer_id(), c.refresh_token())).map_err(|_| BAD)?;
        self.persist(&Zeroizing::new(bytes))?;
        self.signer.store_refresh_credentials(c)
    }
    fn clear_refresh_credentials(&self, origin: &str) -> DesktopResult<()> {
        if origin != self.origin {
            return Err(BAD);
        }
        self.persist(b"null")?;
        self.signer.clear_refresh_credentials(origin)
    }
}
