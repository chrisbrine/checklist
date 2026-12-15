use super::{Error, FileProof, StoredObject, bytes::finish};
use crate::backend::Locator;
use age::x25519;
use std::ffi::{CStr, CString};
use std::fs::File as StdFile;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::{path::Path, sync::Arc};
use tokio::fs::File;
use tokio::io::{AsyncRead, AsyncWrite};
use uuid::Uuid;

mod batch;
mod crypto;
mod disk;
mod write;

use crypto::{async_decrypt_reader, async_encrypt_writer, verify_age_file};
pub use disk::evict_page_cache;
use disk::*;

pub const DEFAULT_BACKUP_ROOT: &str = "/mnt/pool/backups/checklist";
pub const DEFAULT_BACKUP_AGE_IDENTITY_FILE: &str = "/run/fleet-backup-age-key";
type Res<T> = Result<T, Error>;
fn unproved<E>(_: E) -> Error {
    Error::Unproved
}
/// Take Fleet's inherited root descriptor before starting the runtime.
///
/// # Safety
/// The caller must own the inherited descriptor and call this at most once,
/// before starting threads or opening any other descriptors.
pub unsafe fn take_recovery_root() -> Res<OwnedFd> {
    const ROOT_FD: libc::c_int = 3;
    if unsafe { libc::fcntl(ROOT_FD, libc::F_GETFD) } < 0 {
        return Err(Error::Forbidden);
    }
    Ok(unsafe { OwnedFd::from_raw_fd(ROOT_FD) })
}
#[derive(Clone)]
pub(super) struct BackupRoot {
    directory: Arc<StdFile>,
    identity: Arc<x25519::Identity>,
    recipient: Arc<dyn age::Recipient + Send + Sync>,
}
impl BackupRoot {
    pub(super) fn open(root: &Path, identity: &Path) -> Res<Self> {
        Self::new(open_private_directory(root)?, load_identity(identity)?)
    }
    pub(super) fn from_fd(root: OwnedFd, identity: &Path) -> Res<Self> {
        Self::new(root.into(), load_identity(identity)?)
    }
    fn new(directory: StdFile, identity: x25519::Identity) -> Res<Self> {
        require_private(&directory, None, true)?;
        if unsafe { libc::fcntl(directory.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
            return Err(Error::Unproved);
        }
        let recipient: Arc<dyn age::Recipient + Send + Sync> = Arc::new(identity.to_public());
        Ok(Self {
            directory: Arc::new(directory),
            identity: Arc::new(identity),
            recipient,
        })
    }
    fn parents(&self, key: &BackupKey, create: bool) -> Res<Option<Vec<StdFile>>> {
        let mut parents = Vec::with_capacity(key.parents.len());
        for part in &key.parents {
            let parent = parents.last().unwrap_or(self.directory.as_ref());
            let Some(dir) = directory_at(parent, part, create)? else {
                return Ok(None);
            };
            parents.push(dir);
        }
        Ok(Some(parents))
    }
    pub(super) async fn absent(&self, locator: &Locator) -> Res<bool> {
        let (key, root) = (BackupKey::new(locator)?, self.clone());
        disk(move || {
            let Some(parents) = root.parents(&key, false)? else {
                return Ok(true);
            };
            Ok(file_at(last_parent(&parents), &key.name)?.is_none())
        })
        .await
    }
    pub(super) async fn read(&self, locator: &Locator) -> Res<impl AsyncRead + Unpin> {
        let (key, root) = (BackupKey::new(locator)?, self.clone());
        let file = disk(move || {
            let parents = root.parents(&key, false)?.ok_or(Error::Missing)?;
            file_at(last_parent(&parents), &key.name)?.ok_or(Error::Missing)
        })
        .await?;
        async_decrypt_reader(&self.identity, File::from_std(file)).await
    }
    pub(super) async fn spool_reader(&self, file: File) -> Res<impl AsyncRead + Unpin + use<>> {
        async_decrypt_reader(&self.identity, file).await
    }
    pub(super) async fn spool_writer<'a>(
        &self,
        f: &'a mut File,
    ) -> Res<impl AsyncWrite + Unpin + use<'a>> {
        async_encrypt_writer(self.recipient.as_ref(), f).await
    }
    pub(super) async fn verify(&self, object: &StoredObject) -> Res<()> {
        let (key, expected, root) = (BackupKey::new(&object.locator)?, object.proof, self.clone());
        disk(move || {
            let parents = root.parents(&key, false)?.ok_or(Error::Missing)?;
            let file = file_at(last_parent(&parents), &key.name)?.ok_or(Error::Missing)?;
            verify_age_file(&root.identity, &file, expected)?;
            sync_parents(&root.directory, &parents)?;
            evict_page_cache(&file);
            Ok(())
        })
        .await
    }
    pub(super) async fn remove_batch(&self, locators: &[Locator]) -> Res<()> {
        if locators.is_empty() {
            return Ok(());
        }
        let keys: Vec<BackupKey> = locators.iter().map(BackupKey::new).collect::<Res<_>>()?;
        if keys.iter().any(|k| k.parents != keys[0].parents) {
            return Err(Error::Forbidden);
        }
        let root = self.clone();
        disk(move || {
            let Some(parents) = root.parents(&keys[0], false)? else {
                return Ok(());
            };
            let parent = last_parent(&parents);
            for key in &keys {
                remove_file(parent, &key.pending)?;
                remove_file(parent, &key.name)?;
                if file_at(parent, &key.name)?.is_some() {
                    return Err(Error::Unproved);
                }
            }
            sync(parent)
        })
        .await
    }
    pub(super) async fn finish_retirement(&self, generation: Uuid, manifest: &Locator) -> Res<()> {
        let key = BackupKey::new(manifest)?;
        if key.parents[2].to_bytes() != generation.to_string().as_bytes()
            || key.parents[3].as_c_str() != c"manifest"
        {
            return Err(Error::Forbidden);
        }
        let root = self.directory.clone();
        disk(move || {
            let sys = directory_at(&root, c"system", false)?.ok_or(Error::Unproved)?;
            let backups = directory_at(&sys, c"backups", false)?.ok_or(Error::Unproved)?;
            retire_directory(&backups, &key.parents[2])?;
            sync(&backups)
        })
        .await
    }
}
fn retire_directory(backups: &StdFile, name: &CStr) -> Res<()> {
    let Some(parent) = directory_at(backups, name, false)? else {
        return Ok(());
    };
    for kind in [c"managed", c"database", c"manifest"] {
        if directory_at(&parent, kind, false)?.is_some() {
            unlink_at(&parent, kind, libc::AT_REMOVEDIR)?;
        }
    }
    sync(&parent)?;
    unlink_at(backups, name, libc::AT_REMOVEDIR)
}
/// Publish Fleet's marker only after the worker has initialized and verified its locks.
pub async fn publish_recovery_ready() -> Res<()> {
    disk(|| publish_ready(Path::new("/run/checklist-recovery"))).await
}
fn publish_ready(path: &Path) -> Res<()> {
    let dir = open_private_directory(path)?;
    let mut file = new_file_at(&dir, c"ready.pending")?;
    file.write_all(b"ready\n").map_err(unproved)?;
    sync(&file)?;
    rename_file(&dir, c"ready.pending", c"ready")?;
    sync(&dir)
}
fn load_identity(path: &Path) -> Res<x25519::Identity> {
    use age::secrecy::{ExposeSecret, SecretString};
    let file = path
        .is_absolute()
        .then(|| open_read(path))
        .ok_or(Error::Forbidden)??;
    require_private(&file, None, false)?;
    let meta = file.metadata().map_err(unproved)?;
    if meta.mode() & 0o7777 != 0o600 || meta.len() > 4096 {
        return Err(Error::Forbidden);
    }
    let mut text = String::new();
    let read = file.take(4097).read_to_string(&mut text);
    let text = SecretString::from(text);
    if read.map_err(unproved)? > 4096 {
        return Err(Error::Forbidden);
    }
    let keys = text.expose_secret().lines().map(str::trim);
    let mut keys = keys.filter(|l| !l.is_empty() && !l.starts_with('#'));
    let id = keys.next().ok_or(Error::Forbidden)?;
    keys.next()
        .is_none()
        .then(|| id.parse().map_err(|_| Error::Forbidden))
        .ok_or(Error::Forbidden)?
}
struct BackupKey {
    parents: [CString; 4],
    name: CString,
    pending: CString,
}
impl BackupKey {
    fn new(locator: &Locator) -> Res<Self> {
        let path = locator
            .key()
            .strip_prefix("system/backups/")
            .ok_or(Error::Forbidden)?;
        let (gen_id, path) = path.split_once('/').ok_or(Error::Forbidden)?;
        let (kind, name) = path.split_once('/').ok_or(Error::Forbidden)?;
        let valid_kind = matches!(kind, "database" | "managed" | "manifest");
        if !uuid_segment(gen_id) || !uuid_segment(name) || !valid_kind {
            return Err(Error::Forbidden);
        }
        let part = |s: &str| CString::new(s).map_err(|_| Error::Forbidden);
        let parents = [
            c"system".into(),
            c"backups".into(),
            part(gen_id)?,
            part(kind)?,
        ];
        Ok(Self {
            parents,
            name: part(name)?,
            pending: part(&format!("{name}.pending"))?,
        })
    }
}
fn uuid_segment(part: &str) -> bool {
    Uuid::parse_str(part).is_ok_and(|id| id.to_string() == part)
}
#[cfg(test)]
mod tests;
