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

pub use batch::CloneOutcome;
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
        Ok(Self { directory: Arc::new(directory), identity: Arc::new(identity), recipient })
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
        let root = self.clone();
        if keys[0].is_sealed_object() {
            if !keys.iter().all(BackupKey::is_sealed_object) {
                return Err(Error::Forbidden);
            }
            return disk(move || remove_sealed_keys(&root, &keys)).await;
        }
        if keys.iter().any(|k| k.parents != keys[0].parents) {
            return Err(Error::Forbidden);
        }
        disk(move || remove_same_parent(&root, &keys)).await
    }
    pub(super) async fn finish_retirement(&self, generation: Uuid, manifest: &Locator) -> Res<()> {
        let key = BackupKey::new(manifest)?;
        if key.parents.len() != 4
            || key.parents[2].to_bytes() != generation.to_string().as_bytes()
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
fn remove_entry(parent: &StdFile, key: &BackupKey) -> Res<()> {
    remove_file(parent, &key.pending)?;
    remove_file(parent, &key.name)?;
    file_at(parent, &key.name)?.is_none().then_some(()).ok_or(Error::Unproved)
}
fn remove_same_parent(root: &BackupRoot, keys: &[BackupKey]) -> Res<()> {
    let Some(parents) = root.parents(&keys[0], false)? else { return Ok(()) };
    let parent = last_parent(&parents);
    for key in keys {
        remove_entry(parent, key)?;
    }
    sync(parent)
}
fn remove_sealed_keys(root: &BackupRoot, keys: &[BackupKey]) -> Res<()> {
    let mut objects_dir = None;
    for key in keys {
        let Some(parents) = root.parents(key, false)? else { continue };
        let parent = last_parent(&parents);
        remove_entry(parent, key)?;
        sync(parent)?;
        let _ = unlink_at(&parents[1], &key.parents[2], libc::AT_REMOVEDIR);
        objects_dir.get_or_insert_with(|| parents.into_iter().nth(1).unwrap());
    }
    objects_dir.as_ref().map_or(Ok(()), sync)
}
struct BackupKey {
    parents: Vec<CString>,
    name: CString,
    pending: CString,
}
impl BackupKey {
    fn new(locator: &Locator) -> Res<Self> {
        let key = locator.key();
        if let Some(path) = key.strip_prefix("system/backups/") {
            return Self::parse_backup_path(path);
        }
        let path = key.strip_prefix("system/objects/").ok_or(Error::Forbidden)?;
        Self::parse_object_path(path)
    }
    fn parse_backup_path(path: &str) -> Res<Self> {
        let (gen_id, rest) = path.split_once('/').ok_or(Error::Forbidden)?;
        let (kind, name) = rest.split_once('/').ok_or(Error::Forbidden)?;
        let ok = uuid_segment(gen_id) && uuid_segment(name)
            && matches!(kind, "database" | "managed" | "manifest");
        if !ok { return Err(Error::Forbidden); }
        let parents = vec![c"system".into(), c"backups".into(), cstr_part(gen_id)?, cstr_part(kind)?];
        Ok(Self { parents, name: cstr_part(name)?, pending: cstr_part(&format!("{name}.pending"))? })
    }
    fn parse_object_path(path: &str) -> Res<Self> {
        let (object_id, digest) = path.split_once('/').ok_or(Error::Forbidden)?;
        if !uuid_segment(object_id) || !sha256_segment(digest) { return Err(Error::Forbidden); }
        let parents = vec![c"system".into(), c"objects".into(), cstr_part(object_id)?];
        Ok(Self { parents, name: cstr_part(digest)?, pending: cstr_part(&format!("{digest}.pending"))? })
    }
    pub(super) fn is_sealed_object(&self) -> bool {
        self.parents.len() == 3 && self.parents[1].as_c_str() == c"objects"
    }
    pub(super) fn is_managed_backup(&self) -> bool {
        self.parents.len() == 4 && self.parents[3].as_c_str() == c"managed"
    }
    pub(super) fn object_id(&self) -> Option<Uuid> {
        let raw = if self.is_sealed_object() {
            self.parents[2].as_bytes()
        } else {
            self.name.as_bytes()
        };
        Uuid::try_parse_ascii(raw).ok()
    }
}
fn cstr_part(part: &str) -> Res<CString> {
    CString::new(part).map_err(|_| Error::Forbidden)
}
fn uuid_segment(part: &str) -> bool {
    Uuid::parse_str(part).is_ok_and(|id| id.to_string() == part)
}
fn sha256_segment(part: &str) -> bool {
    part.len() == 64 && part.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}
#[cfg(test)]
mod tests;
