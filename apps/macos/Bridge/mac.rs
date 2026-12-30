//! In-process macOS adapter, compiled into the signed desktop target only.
use super::Binding;
#[path = "pairing.rs"]
pub(crate) mod pairing;
use crate::{Args, platform::private::Directory};
use anyhow::{Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use checklist_desktop_core::{
    DesktopError, DesktopResult, MemoryOwnerKeyStore, OwnerKeyStore, RefreshCredentials,
};
use checklist_domain::identity::{Digest, Envelope, PublicKey, Signature, encode_secret};
use clap::Parser;
use ring::{
    aead::{AES_256_GCM, LessSafeKey, UnboundKey},
    rand::{SecureRandom, SystemRandom},
};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};
use uuid::Uuid;
use zeroize::Zeroizing;

unsafe extern "C" {
    fn checklist_owner(op: i32, data: *const u8, len: usize, out: *mut u8, size: usize) -> isize;
}

const BAD: DesktopError = DesktopError::KeyStore("Mac owner identity unavailable or changed");

fn call(op: i32, input: &[u8]) -> DesktopResult<Zeroizing<Vec<u8>>> {
    let mut out = Zeroizing::new(vec![0; if op == 7 { 512 * 1024 } else { 16384 }]);
    // Select the isolated store before any signing or file operation. Swift
    // independently checks the process arguments and refuses mismatches.
    let op = if std::env::args().nth(1).as_deref() == Some("--smoke-test") {
        op + 100
    } else {
        op
    };
    // SAFETY: the synchronous Swift entry point checks capacity and retains no pointers.
    let n =
        unsafe { checklist_owner(op, input.as_ptr(), input.len(), out.as_mut_ptr(), out.len()) };
    if n < 0 || n as usize > out.len() {
        return Err(BAD);
    }
    out.truncate(n as usize);
    Ok(out)
}

#[derive(Deserialize)]
struct Launch {
    bundle: String,
    digest: String,
    origin: String,
}

pub fn args() -> Result<Args> {
    let launch: Launch = serde_json::from_slice(&call(0, &[])?)?;
    let extra: Vec<_> = std::env::args().skip(1).collect();
    if matches!(extra.as_slice(), [mode] if mode == "--verify-continuity") {
        verify_continuity(&launch)?;
        std::process::exit(0);
    }
    parse(&launch, &extra)
}

fn parse(launch: &Launch, extra: &[String]) -> Result<Args> {
    let mut argv = vec![
        "ChecklistApp",
        "--bundle",
        &launch.bundle,
        "--bundle-sha256",
        &launch.digest,
    ];
    match extra {
        [mode] if mode == "--smoke-test" => argv.push("--smoke-test"),
        [mode, flag, path] if mode == "--smoke-test" && flag == "--fixture-ca" => {
            argv.extend(["--smoke-test", "--fixture-ca", path.as_str()]);
        }
        [] => argv.extend(["--server", &launch.origin]),
        _ => anyhow::bail!("the Mac bundle accepts only its signed resources"),
    }
    Args::try_parse_from(argv).map_err(Into::into)
}

fn verify_continuity(launch: &Launch) -> Result<()> {
    // Even the offline continuity probe must refuse an unverified build.
    crate::assets::Assets::load(std::path::Path::new(&launch.bundle), Some(&launch.digest))?;
    let owner = Owner::open(&launch.origin)?;
    ensure!(owner.public.as_bytes() == call(4, &[])?.as_slice(), BAD);
    println!("Existing owner pin and Secure Enclave signing verified locally");
    Ok(())
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Scope {
    origin: String,
    #[serde(rename = "serverID")]
    server: Uuid,
    incarnation: Uuid,
    authority_epoch: String,
    issuer: String,
    issuer_generation: String,
}

#[derive(Deserialize)]
struct Identity {
    scope: Scope,
    #[serde(rename = "publicKey")]
    public: String,
    refresh: Option<String>,
}

// Isolated tests and the loopback smoke run never open the real device.
pub struct Keys(Box<dyn OwnerKeyStore>);

impl Keys {
    pub fn launch(
        dir: Arc<Directory>,
        origin: &str,
        isolated: bool,
    ) -> Result<(Self, LessSafeKey, bool)> {
        if !isolated {
            let bytes = call(8, &[])?;
            if !bytes.is_empty() {
                ensure!(dir.read("binding")?.is_none(), BAD);
                let pending = pairing::Pending(PublicKey::from_sec1(&bytes)?);
                let cipher = local_cipher(&dir, pending.public_key_fingerprint()?, true)?;
                return Ok((Self(Box::new(pending)), cipher, true));
            }
        }
        let (keys, cipher) = Self::open(dir, origin, isolated)?;
        Ok((keys, cipher, false))
    }

    pub fn open(dir: Arc<Directory>, origin: &str, isolated: bool) -> Result<(Self, LessSafeKey)> {
        let signer: Box<dyn OwnerKeyStore> = if isolated {
            Box::new(MemoryOwnerKeyStore::generate()?)
        } else {
            Box::new(Owner::open(origin)?)
        };
        let fingerprint = signer.public_key_fingerprint()?;
        Ok((Self(signer), local_cipher(&dir, fingerprint, isolated)?))
    }
}

impl OwnerKeyStore for Keys {
    fn public_key(&self) -> DesktopResult<PublicKey> {
        self.0.public_key()
    }
    fn public_key_fingerprint(&self) -> DesktopResult<Digest> {
        self.0.public_key_fingerprint()
    }
    fn sign_envelope(&self, e: &Envelope) -> DesktopResult<Signature> {
        self.0.sign_envelope(e)
    }
    fn load_refresh_credentials(&self, origin: &str) -> DesktopResult<Option<RefreshCredentials>> {
        self.0.load_refresh_credentials(origin)
    }
    fn store_refresh_credentials(&self, next: RefreshCredentials) -> DesktopResult<()> {
        self.0.store_refresh_credentials(next)
    }
    fn clear_refresh_credentials(&self, origin: &str) -> DesktopResult<()> {
        self.0.clear_refresh_credentials(origin)
    }
}

struct Owner {
    scope: Scope,
    public: PublicKey,
    refresh: Mutex<Option<RefreshCredentials>>,
}

impl Owner {
    fn open(origin: &str) -> Result<Self> {
        let record: Identity = serde_json::from_slice(&call(1, &[])?)?;
        let scope = record.scope;
        ensure!(scope.origin == origin, BAD);
        let public = PublicKey::from_sec1(&STANDARD.decode(&record.public)?)?;
        let refresh = record
            .refresh
            .map(|s| RefreshCredentials::new(origin, &scope.issuer, &s))
            .transpose()?;
        Ok(Self {
            scope,
            public,
            refresh: Mutex::new(refresh),
        })
    }

    fn rotate(&self, next: Option<RefreshCredentials>) -> DesktopResult<()> {
        #[derive(Serialize)]
        struct Rotation<'a> {
            scope: &'a Scope,
            #[serde(rename = "publicKey")]
            public: String,
            previous: Option<&'a str>,
            next: Option<&'a str>,
        }
        let mut current = self.refresh.lock().map_err(|_| BAD)?;
        let request = Rotation {
            scope: &self.scope,
            public: STANDARD.encode(self.public.as_bytes()),
            previous: current.as_ref().map(RefreshCredentials::refresh_token),
            next: next.as_ref().map(RefreshCredentials::refresh_token),
        };
        call(
            3,
            &Zeroizing::new(serde_json::to_vec(&request).map_err(|_| BAD)?),
        )?;
        *current = next;
        Ok(())
    }
}

fn local_cipher(dir: &Directory, fingerprint: Digest, isolated: bool) -> Result<LessSafeKey> {
    let mut secret = Zeroizing::new(vec![0; 32]);
    if isolated {
        SystemRandom::new().fill(&mut secret).map_err(|_| BAD)?;
    } else {
        // Never silently replace a key when an encrypted desktop profile exists.
        let operation = if dir.read("binding")?.is_some() { 5 } else { 6 };
        secret = call(operation, fingerprint.as_bytes())?;
    }
    Ok(LessSafeKey::new(
        UnboundKey::new(&AES_256_GCM, &secret).map_err(|_| BAD)?,
    ))
}

impl OwnerKeyStore for Owner {
    fn public_key(&self) -> DesktopResult<PublicKey> {
        Ok(self.public)
    }
    fn public_key_fingerprint(&self) -> DesktopResult<Digest> {
        Ok(self.public.fingerprint())
    }

    fn sign_envelope(&self, e: &Envelope) -> DesktopResult<Signature> {
        let pin = &self.scope;
        if e.v != 1
            || e.origin != pin.origin
            || e.server_id != pin.server
            || e.incarnation != pin.incarnation
            || e.issuer_id != pin.issuer
            || e.issuer_generation != pin.issuer_generation
        {
            return Err(BAD);
        }
        // Compare the current installation again inside the signer. The owner may
        // have revoked or replaced this binding since the command was prepared.
        #[derive(Serialize)]
        struct Signing<'a> {
            scope: &'a Scope,
            #[serde(rename = "publicKey")]
            public: String,
            message: String,
        }
        let request = Signing {
            scope: pin,
            public: STANDARD.encode(self.public.as_bytes()),
            message: STANDARD.encode(e.message().map_err(|_| BAD)?),
        };
        let bytes = call(2, &serde_json::to_vec(&request).map_err(|_| BAD)?)?;
        let sig = Signature::parse(&encode_secret(&bytes)).map_err(|_| BAD)?;
        self.public.verify(e, &sig).map_err(|_| BAD)?;
        Ok(sig)
    }

    fn load_refresh_credentials(&self, origin: &str) -> DesktopResult<Option<RefreshCredentials>> {
        if origin != self.scope.origin {
            return Err(BAD);
        }
        Ok(self.refresh.lock().map_err(|_| BAD)?.clone())
    }

    fn store_refresh_credentials(&self, next: RefreshCredentials) -> DesktopResult<()> {
        if next.origin() != self.scope.origin || next.issuer_id() != self.scope.issuer {
            return Err(BAD);
        }
        self.rotate(Some(next))
    }

    fn clear_refresh_credentials(&self, origin: &str) -> DesktopResult<()> {
        if origin != self.scope.origin {
            return Err(BAD);
        }
        self.rotate(None)
    }
}

pub(crate) use pairing::migrate;

#[cfg(test)]
#[path = "launch_tests.rs"]
mod tests;
