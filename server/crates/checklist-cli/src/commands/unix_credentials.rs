//! User-owned Unix credential files. Encryption protects a copied credential file.
//! Access to the whole directory, including its private key, permits decryption.

use checklist_client::commands::zeroize_bytes;
use ring::{
    aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey},
    rand::{SecureRandom, SystemRandom},
};
use std::{
    env,
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, ErrorKind, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

const KEY_BYTES: usize = 32;
const NONCE_BYTES: usize = 12;

pub(super) struct UnixCredentialStore {
    dir: PathBuf,
}

impl UnixCredentialStore {
    pub(super) fn open() -> io::Result<Self> {
        let home = env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .ok_or(ErrorKind::NotFound)?;
        let metadata = fs::symlink_metadata(&home)?;
        if !metadata.is_dir() || !owned(&metadata) || metadata.mode() & 0o022 != 0 {
            return Err(ErrorKind::PermissionDenied.into());
        }
        let dir = home.join(".checklist-credentials");
        match DirBuilder::new().mode(0o700).create(&dir) {
            Err(e) if e.kind() != ErrorKind::AlreadyExists => return Err(e),
            _ => {}
        }
        let store = Self { dir };
        store.verify()?;
        Ok(store)
    }

    pub(super) fn dir(&self) -> &Path {
        &self.dir
    }

    fn verify(&self) -> io::Result<()> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(&self.dir)?;
        check_permissions(&file, 0o700)
    }

    fn key(&self, create: bool) -> io::Result<LessSafeKey> {
        self.verify()?;
        let path = self.dir.join(".key");
        let mut bytes = [0; KEY_BYTES];
        let result = match read_private(&path, KEY_BYTES as u64) {
            Ok(mut file) => file.read_exact(&mut bytes),
            Err(e) if create && e.kind() == ErrorKind::NotFound => {
                random(&mut bytes).and_then(|()| write_new(&path, &bytes))
            }
            Err(e) => Err(e),
        };
        let key = result.and_then(|()| UnboundKey::new(&AES_256_GCM, &bytes).map_err(invalid));
        zeroize_bytes(&mut bytes);
        key.map(LessSafeKey::new)
    }

    pub(super) fn save(&self, name: &str, purpose: &str, plaintext: &[u8]) -> io::Result<()> {
        checklist_cli_host::validate_credential_name(name)?;
        let key = self.key(true)?;
        let mut nonce = [0; NONCE_BYTES];
        random(&mut nonce)?;
        let mut payload = Vec::with_capacity(plaintext.len() + AES_256_GCM.tag_len());
        payload.extend_from_slice(plaintext);
        let aad = Aad::from(format!("{name}\0{purpose}").into_bytes());
        let tag =
            key.seal_in_place_separate_tag(Nonce::assume_unique_for_key(nonce), aad, &mut payload);
        if tag.is_err() {
            zeroize_bytes(&mut payload);
        }
        payload.extend_from_slice(tag.map_err(invalid)?.as_ref());
        payload.extend_from_slice(&nonce);
        let temp = self.dir.join(format!(".pending-{nonce:02x?}"));
        write_new(&temp, &payload)?;
        fs::rename(temp, self.dir.join(format!("{name}.cred")))
    }

    pub(super) fn load(&self, name: &str, purpose: &str, max_bytes: u64) -> io::Result<Vec<u8>> {
        checklist_cli_host::validate_credential_name(name)?;
        let key = self.key(false)?;
        let limit = max_bytes.saturating_add((NONCE_BYTES + AES_256_GCM.tag_len()) as u64);
        let path = self.dir.join(format!("{name}.cred"));
        let file = read_private(&path, limit)?;
        let mut data = Vec::new();
        file.take(limit.saturating_add(1)).read_to_end(&mut data)?;
        if data.len() as u64 > limit || data.len() < NONCE_BYTES {
            return Err(ErrorKind::InvalidData.into());
        }
        let offset = data.len() - NONCE_BYTES;
        let (payload, nonce) = data.split_at_mut(offset);
        let nonce = Nonce::try_assume_unique_for_key(nonce).map_err(invalid)?;
        let aad = Aad::from(format!("{name}\0{purpose}").into_bytes());
        let len = match key.open_in_place(nonce, aad, payload) {
            Ok(plaintext) => plaintext.len(),
            Err(error) => {
                zeroize_bytes(&mut data);
                return Err(invalid(error));
            }
        };
        data.truncate(len);
        Ok(data)
    }
}

fn owned(metadata: &fs::Metadata) -> bool {
    // SAFETY: geteuid takes no arguments and has no preconditions.
    metadata.uid() == unsafe { libc::geteuid() }
}

fn check_permissions(file: &File, mode: u32) -> io::Result<()> {
    let metadata = file.metadata()?;
    if !owned(&metadata) || metadata.mode() & 0o7777 != mode {
        return Err(ErrorKind::PermissionDenied.into());
    }
    #[cfg(target_os = "macos")]
    checklist_cli_host::shim::supervised::reject_extended_acl(std::os::fd::AsFd::as_fd(file))?;
    Ok(())
}

fn read_private(path: &Path, limit: u64) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.nlink() != 1 || metadata.len() > limit {
        return Err(ErrorKind::InvalidData.into());
    }
    check_permissions(&file, 0o600)?;
    Ok(file)
}

fn write_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    check_permissions(&file, 0o600)?;
    file.write_all(bytes)?;
    file.sync_all()
}

fn random(bytes: &mut [u8]) -> io::Result<()> {
    SystemRandom::new().fill(bytes).map_err(invalid)
}

fn invalid(_: ring::error::Unspecified) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, "credential protection failed")
}
