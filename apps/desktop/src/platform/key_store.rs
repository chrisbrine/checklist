#[cfg(windows)]
use super::cng::Device;
#[cfg(target_os = "macos")]
use super::mac::Device;
use super::{private::Directory, vault::Vault};
use anyhow::{Result, ensure};
use checklist_desktop_core::{DesktopError, DesktopResult, OwnerKeyStore, RefreshCredentials};
#[cfg(target_os = "linux")]
use checklist_domain::identity::Attestor;
use checklist_domain::identity::{Digest, Envelope, PublicKey, Signature};
#[cfg(target_os = "linux")]
type Device = Attestor;
use ring::{
    aead::{AES_256_GCM, LessSafeKey, UnboundKey},
    rand::{SecureRandom, SystemRandom},
};
use std::sync::Arc;
use zeroize::Zeroizing;

pub struct Keys {
    signer: Device,
    memory: std::sync::Mutex<Option<RefreshCredentials>>,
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
        let (signer, cipher) = device(vault.as_ref(), origin, isolated)?;
        Ok((
            Self {
                origin: origin.to_owned(),
                signer,
                vault,
                memory: Default::default(),
            },
            cipher,
        ))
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
        #[cfg(target_os = "linux")]
        return Ok(self.signer.public_key());
        #[cfg(not(target_os = "linux"))]
        return self.signer.public().map_err(|_| BAD);
    }
    fn public_key_fingerprint(&self) -> DesktopResult<Digest> {
        Ok(self.public_key()?.fingerprint())
    }
    fn sign_envelope(&self, e: &Envelope) -> DesktopResult<Signature> {
        if e.v != 1 || e.origin != self.origin {
            return Err(BAD);
        }
        #[cfg(target_os = "linux")]
        return self.signer.sign_canonical(e).map_err(|_| BAD);
        #[cfg(not(target_os = "linux"))]
        return self.signer.sign(e).map_err(|_| BAD);
    }
    fn load_refresh_credentials(&self, origin: &str) -> DesktopResult<Option<RefreshCredentials>> {
        if origin != self.origin {
            return Ok(None);
        }
        let Some(vault) = &self.vault else {
            return Ok(self.memory.lock().map_err(|_| BAD)?.clone());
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
        if self.vault.is_none() {
            *self.memory.lock().map_err(|_| BAD)? = Some(c);
        }
        Ok(())
    }
    fn clear_refresh_credentials(&self, origin: &str) -> DesktopResult<()> {
        if origin != self.origin {
            return Err(BAD);
        }
        self.persist(b"null")?;
        *self.memory.lock().map_err(|_| BAD)? = None;
        Ok(())
    }
}

fn local_secret() -> Result<Zeroizing<Vec<u8>>> {
    let mut bytes = Zeroizing::new(vec![0; 32]);
    SystemRandom::new().fill(&mut bytes).map_err(|_| BAD)?;
    Ok(bytes)
}

fn cipher(bytes: &[u8]) -> Result<LessSafeKey> {
    Ok(LessSafeKey::new(
        UnboundKey::new(&AES_256_GCM, bytes).map_err(|_| BAD)?,
    ))
}

#[cfg(target_os = "linux")]
fn device(vault: Option<&Vault>, _: &str, _: bool) -> Result<(Device, LessSafeKey)> {
    let vault = vault.ok_or(BAD)?;
    let secret = match vault.get("owner-v1")? {
        Some(bytes) => Zeroizing::new(bytes),
        None => {
            let mut bytes = local_secret()?;
            bytes.extend_from_slice(&Zeroizing::new(Attestor::generate_key()?));
            vault.put("owner-v1", &bytes)?;
            bytes
        }
    };
    ensure!(secret.len() > 32, "invalid device key");
    Ok((Attestor::from_pkcs8(&secret[32..])?, cipher(&secret[..32])?))
}

#[cfg(not(target_os = "linux"))]
fn device(vault: Option<&Vault>, origin: &str, isolated: bool) -> Result<(Device, LessSafeKey)> {
    let name = format!(
        "org.checklist.desktop.v2.{}",
        Digest::hash(origin.as_bytes())
    );
    let saved = local_record(vault)?;
    let signer = Device::open(&name, isolated, !isolated && saved.is_some())?;
    let fingerprint = signer.public()?.fingerprint();
    if let Some(bytes) = saved {
        ensure!(
            bytes.len() == 64 && (isolated || &bytes[32..] == fingerprint.as_bytes()),
            "wrong device key"
        );
        return Ok((signer, cipher(&bytes[..32])?));
    }
    Ok((signer, create_local(vault, fingerprint)?))
}

#[cfg(not(target_os = "linux"))]
fn create_local(vault: Option<&Vault>, fingerprint: Digest) -> Result<LessSafeKey> {
    let mut secret = local_secret()?;
    let key = cipher(&secret)?;
    secret.extend_from_slice(fingerprint.as_bytes());
    if let Some(v) = vault {
        v.put("local-v2", &secret)?;
    }
    Ok(key)
}

#[cfg(not(target_os = "linux"))]
fn local_record(vault: Option<&Vault>) -> Result<Option<Zeroizing<Vec<u8>>>> {
    Ok(vault
        .map(|v| v.get("local-v2"))
        .transpose()?
        .flatten()
        .map(Zeroizing::new))
}
