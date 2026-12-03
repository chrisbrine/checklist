use super::{Error, FileProof, StoredObject, bytes::copy_verified};
use crate::backend::Locator;
use age::{Decryptor, Encryptor, x25519};
use futures_util::io;
use std::{
    ffi::{CStr, CString},
    fs::{File as StdFile, OpenOptions},
    io::{ErrorKind, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    path::Path,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll, ready},
};
use tokio::{
    fs::File,
    io::{AsyncRead, AsyncWrite, AsyncWriteExt, ReadBuf},
};
use uuid::Uuid;

mod disk;

use disk::{
    READ_FILE, directory_at, disk, file_at, last_parent, new_file_at, open_private_directory,
    remove_file, rename_file, require_private, sync, sync_parents, unlink_at,
};

pub const DEFAULT_BACKUP_ROOT: &str = "/mnt/pool/backups/checklist";
pub const DEFAULT_BACKUP_AGE_IDENTITY_FILE: &str = "/run/fleet-backup-age-key";
const AGE_HEADER_LIMIT: usize = 4096;
/// Take Fleet's inherited root descriptor before starting the runtime.
///
/// # Safety
/// The caller must own the inherited descriptor and call this at most once,
/// before starting threads or opening any other descriptors.
pub unsafe fn take_recovery_root() -> Result<OwnedFd, Error> {
    const ROOT_FD: libc::c_int = 3;
    // SAFETY: F_GETFD only inspects the descriptor table.
    if unsafe { libc::fcntl(ROOT_FD, libc::F_GETFD) } < 0 {
        return Err(Error::Forbidden);
    }
    // SAFETY: Fleet transfers ownership and the caller guarantees exclusive adoption.
    Ok(unsafe { OwnedFd::from_raw_fd(ROOT_FD) })
}

#[derive(Clone)]
pub(super) struct BackupRoot {
    directory: Arc<StdFile>,
    identity: Arc<x25519::Identity>,
}

impl BackupRoot {
    pub(super) fn open(root: &Path, identity: &Path) -> Result<Self, Error> {
        Self::new(open_private_directory(root)?, load_identity(identity)?)
    }

    pub(super) fn from_fd(root: OwnedFd, identity: &Path) -> Result<Self, Error> {
        Self::new(root.into(), load_identity(identity)?)
    }

    fn new(directory: StdFile, identity: x25519::Identity) -> Result<Self, Error> {
        require_private(&directory, None, true)?;
        let fd = directory.as_raw_fd();
        // The guard deliberately leaves its directory open across exec. Grandchildren
        // such as pg_dump must not inherit the adopted backup capability.
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
            return Err(Error::Unproved);
        }
        Ok(Self {
            directory: Arc::new(directory),
            identity: Arc::new(identity),
        })
    }

    fn parents(&self, key: &BackupKey, create: bool) -> Result<Option<Vec<StdFile>>, Error> {
        let mut parents: Vec<StdFile> = Vec::with_capacity(key.parents.len());
        for part in &key.parents {
            let parent = parents.last().unwrap_or(self.directory.as_ref());
            let Some(directory) = directory_at(parent, part, create)? else {
                return Ok(None);
            };
            parents.push(directory);
        }
        Ok(Some(parents))
    }

    pub(super) async fn absent(&self, locator: &Locator) -> Result<bool, Error> {
        let key = BackupKey::new(locator)?;
        let root = self.clone();
        disk(move || {
            let Some(parents) = root.parents(&key, false)? else {
                return Ok(true);
            };
            Ok(file_at(last_parent(&parents), &key.name)?.is_none())
        })
        .await
    }

    pub(super) async fn read(&self, locator: &Locator) -> Result<impl AsyncRead + Unpin, Error> {
        let key = BackupKey::new(locator)?;
        let root = self.clone();
        let file = disk(move || {
            let parents = root.parents(&key, false)?.ok_or(Error::Missing)?;
            file_at(last_parent(&parents), &key.name)?.ok_or(Error::Missing)
        })
        .await?;
        self.decrypt(file).await
    }

    async fn decrypt(&self, file: StdFile) -> Result<impl AsyncRead + Unpin + use<>, Error> {
        self.spool_reader(File::from_std(file)).await
    }

    pub(super) async fn spool_reader(
        &self,
        file: File,
    ) -> Result<impl AsyncRead + Unpin + use<>, Error> {
        let header_finished = Arc::new(AtomicBool::new(false));
        let decoder = Decryptor::new_async(AgeInput {
            file,
            header_finished: header_finished.clone(),
            remaining: AGE_HEADER_LIMIT,
        })
        .await
        .map_err(|_| Error::Unproved)?;
        header_finished.store(true, Ordering::Relaxed);
        let stream = decoder
            .decrypt_async(std::iter::once(self.identity.as_ref() as &dyn age::Identity))
            .map_err(|_| Error::Unproved)?;
        Ok(TokioIo(stream))
    }

    pub(super) async fn spool_writer<'a>(
        &self,
        file: &'a mut File,
    ) -> Result<impl AsyncWrite + Unpin + use<'a>, Error> {
        encrypt_writer(&self.identity, file).await
    }

    pub(super) async fn verify(&self, object: &StoredObject) -> Result<(), Error> {
        let key = BackupKey::new(&object.locator)?;
        let root = self.clone();
        let (parents, file) = disk(move || {
            let parents = root.parents(&key, false)?.ok_or(Error::Missing)?;
            let file = file_at(last_parent(&parents), &key.name)?.ok_or(Error::Missing)?;
            Ok((parents, file))
        })
        .await?;
        copy_verified(self.decrypt(file).await?, tokio::io::sink(), object.proof).await?;
        let root = self.directory.clone();
        disk(move || sync_parents(&root, &parents)).await
    }

    pub(super) async fn write(
        &self,
        locator: &Locator,
        reader: impl AsyncRead + Unpin,
        expected: FileProof,
    ) -> Result<(), Error> {
        let key = BackupKey::new(locator)?;
        let root = self.clone();
        let (pending, file) = disk(move || {
            let parents = root.parents(&key, true)?.ok_or(Error::Unproved)?;
            let parent = last_parent(&parents);
            if file_at(parent, &key.name)?.is_some() {
                return Err(Error::Changed);
            }
            // The exact-locator effect fence guarantees one writer. A retry
            // replaces the interrupted encrypted staging file.
            remove_file(parent, &key.pending)?;
            let file = new_file_at(parent, &key.pending)?;
            Ok((
                PendingFile {
                    key,
                    parents,
                    armed: true,
                },
                file,
            ))
        })
        .await?;

        let mut file = File::from_std(file);
        encrypt(&self.identity, reader, &mut file, expected).await?;
        file.sync_all().await.map_err(|_| Error::Unproved)?;

        let (mut pending, staged) = disk(move || {
            let staged = file_at(pending.parent(), &pending.key.pending)?.ok_or(Error::Unproved)?;
            Ok((pending, staged))
        })
        .await?;
        copy_verified(self.decrypt(staged).await?, tokio::io::sink(), expected).await?;
        let root = self.directory.clone();
        disk(move || {
            let parent = pending.parent();
            if file_at(parent, &pending.key.name)?.is_some() {
                return Err(Error::Changed);
            }
            rename_file(parent, &pending.key.pending, &pending.key.name)?;
            pending.armed = false;
            sync_parents(&root, &pending.parents)
        })
        .await
    }

    pub(super) async fn remove(&self, locator: &Locator) -> Result<(), Error> {
        let key = BackupKey::new(locator)?;
        let root = self.clone();
        disk(move || {
            if let Some(parents) = root.parents(&key, false)? {
                let parent = last_parent(&parents);
                remove_file(parent, &key.pending)?;
                remove_file(parent, &key.name)?;
                // Replay must also sync a directory whose prior unlink committed.
                sync(parent)?;
            }
            Ok(())
        })
        .await
    }

    pub(super) async fn finish_retirement(
        &self,
        generation: Uuid,
        manifest: &Locator,
    ) -> Result<(), Error> {
        let key = BackupKey::new(manifest)?;
        if key.parents[2].to_bytes() != generation.to_string().as_bytes()
            || key.parents[3].as_c_str() != c"manifest"
        {
            return Err(Error::Forbidden);
        }
        let root = self.directory.clone();
        disk(move || {
            let system = directory_at(&root, c"system", false)?.ok_or(Error::Unproved)?;
            let backups = directory_at(&system, c"backups", false)?.ok_or(Error::Unproved)?;
            retire_directory(&backups, &key.parents[2])?;
            sync(&backups)
        })
        .await
    }
}

fn retire_directory(backups: &StdFile, name: &CStr) -> Result<(), Error> {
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

struct PendingFile {
    key: BackupKey,
    parents: Vec<StdFile>,
    armed: bool,
}

impl PendingFile {
    fn parent(&self) -> &StdFile {
        last_parent(&self.parents)
    }
}

impl Drop for PendingFile {
    fn drop(&mut self) {
        // The file holds ciphertext even if the task or its reader stops.
        // A process stop leaves its exact path for retry or retirement.
        if self.armed && remove_file(self.parent(), &self.key.pending).is_ok() {
            let _ = sync(self.parent());
        }
    }
}

/// Publish Fleet's marker only after the worker has initialized and verified its locks.
pub async fn publish_recovery_ready() -> Result<(), Error> {
    disk(|| publish_ready(Path::new("/run/checklist-recovery"))).await
}

fn publish_ready(path: &Path) -> Result<(), Error> {
    let directory = open_private_directory(path)?;
    let mut file = new_file_at(&directory, c"ready.pending")?;
    file.write_all(b"ready\n").map_err(|_| Error::Unproved)?;
    sync(&file)?;
    rename_file(&directory, c"ready.pending", c"ready")?;
    sync(&directory)
}

fn load_identity(path: &Path) -> Result<x25519::Identity, Error> {
    use age::secrecy::{ExposeSecret, SecretString};

    if !path.is_absolute() {
        return Err(Error::Forbidden);
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(READ_FILE)
        .open(path)
        .map_err(|_| Error::Unproved)?;
    require_private(&file, None, false)?;
    let metadata = file.metadata().map_err(|_| Error::Unproved)?;
    if metadata.mode() & 0o7777 != 0o600 || metadata.len() > 4096 {
        return Err(Error::Forbidden);
    }
    let mut contents = String::new();
    let result = file.take(4097).read_to_string(&mut contents);
    let contents = SecretString::from(contents);
    if result.map_err(|_| Error::Unproved)? > 4096 {
        return Err(Error::Forbidden);
    }
    let mut keys = contents
        .expose_secret()
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'));
    let identity = keys.next().ok_or(Error::Forbidden)?;
    if keys.next().is_some() {
        return Err(Error::Forbidden);
    }
    identity.parse().map_err(|_| Error::Forbidden)
}

async fn encrypt(
    identity: &x25519::Identity,
    reader: impl AsyncRead + Unpin,
    file: &mut File,
    expected: FileProof,
) -> Result<(), Error> {
    let mut writer = encrypt_writer(identity, file).await?;
    copy_verified(reader, &mut writer, expected).await?;
    writer.shutdown().await.map_err(|_| Error::Unproved)
}

async fn encrypt_writer<'a>(
    identity: &x25519::Identity,
    file: &'a mut File,
) -> Result<impl AsyncWrite + Unpin + use<'a>, Error> {
    let recipient = identity.to_public();
    let encryptor = Encryptor::with_recipients(std::iter::once(&recipient as &dyn age::Recipient))
        .map_err(|_| Error::Unproved)?;
    Ok(TokioIo(
        encryptor
            .wrap_async_output(FuturesFile(file))
            .await
            .map_err(|_| Error::Unproved)?,
    ))
}

// The age async API uses futures I/O. Bound header parsing separately because
// a damaged header could otherwise allocate until the end of a large file.
struct AgeInput {
    file: File,
    header_finished: Arc<AtomicBool>,
    remaining: usize,
}

impl io::AsyncRead for AgeInput {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut [u8],
    ) -> Poll<std::io::Result<usize>> {
        let in_header = !self.header_finished.load(Ordering::Relaxed);
        let limit = if in_header {
            if self.remaining == 0 {
                return Poll::Ready(Err(ErrorKind::InvalidData.into()));
            }
            self.remaining.min(buffer.len())
        } else {
            buffer.len()
        };
        let mut buffer = ReadBuf::new(&mut buffer[..limit]);
        ready!(Pin::new(&mut self.file).poll_read(cx, &mut buffer))?;
        let count = buffer.filled().len();
        if in_header {
            self.remaining -= count;
        }
        Poll::Ready(Ok(count))
    }
}

struct FuturesFile<'a>(&'a mut File);

impl io::AsyncWrite for FuturesFile<'_> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut *self.0).poll_write(cx, bytes)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut *self.0).poll_flush(cx)
    }

    fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut *self.0).poll_shutdown(cx)
    }
}

struct TokioIo<T>(T);

impl<T: io::AsyncRead + Unpin> AsyncRead for TokioIo<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let count = ready!(Pin::new(&mut self.0).poll_read(cx, buffer.initialize_unfilled()))?;
        buffer.advance(count);
        Poll::Ready(Ok(()))
    }
}

impl<T: io::AsyncWrite + Unpin> AsyncWrite for TokioIo<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, bytes)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.0).poll_close(cx)
    }
}

struct BackupKey {
    parents: [CString; 4],
    name: CString,
    pending: CString,
}

impl BackupKey {
    fn new(locator: &Locator) -> Result<Self, Error> {
        let mut parts = locator.key().split('/');
        match (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        ) {
            (
                Some("system"),
                Some("backups"),
                Some(generation),
                Some(kind @ ("database" | "managed" | "manifest")),
                Some(name),
                None,
            ) if uuid_segment(generation) && uuid_segment(name) => {
                let component = |name: &str| CString::new(name).map_err(|_| Error::Forbidden);
                Ok(Self {
                    parents: [
                        c"system".into(),
                        c"backups".into(),
                        component(generation)?,
                        component(kind)?,
                    ],
                    name: component(name)?,
                    pending: component(&format!("{name}.pending"))?,
                })
            }
            _ => Err(Error::Forbidden),
        }
    }
}

fn uuid_segment(part: &str) -> bool {
    Uuid::parse_str(part).is_ok_and(|id| id.to_string() == part)
}

#[cfg(test)]
mod tests;
