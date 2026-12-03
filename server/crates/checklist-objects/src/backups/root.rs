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

pub const DEFAULT_BACKUP_ROOT: &str = "/mnt/pool/backups/checklist";
pub const DEFAULT_BACKUP_AGE_IDENTITY_FILE: &str = "/run/fleet-backup-age-key";
const AGE_HEADER_LIMIT: usize = 4096;
const DIRECTORY: libc::c_int = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW;
const READ_FILE: libc::c_int = libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOFOLLOW;
const NEW_FILE: libc::c_int = libc::O_CREAT | libc::O_EXCL | libc::O_RDWR | libc::O_NOFOLLOW;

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
            if let Some(parent) = directory_at(&backups, &key.parents[2], false)? {
                for kind in [c"managed", c"database", c"manifest"] {
                    if directory_at(&parent, kind, false)?.is_some() {
                        unlink_at(&parent, kind, libc::AT_REMOVEDIR)?;
                    }
                }
                sync(&parent)?;
                unlink_at(&backups, &key.parents[2], libc::AT_REMOVEDIR)?;
            }
            sync(&backups)
        })
        .await
    }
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

fn open_private_directory(path: &Path) -> Result<StdFile, Error> {
    if !path.is_absolute() {
        return Err(Error::Forbidden);
    }
    let directory = OpenOptions::new()
        .read(true)
        .custom_flags(DIRECTORY)
        .open(path)
        .map_err(|_| Error::Unproved)?;
    require_private(&directory, None, true)?;
    Ok(directory)
}

fn require_private(file: &StdFile, parent: Option<&StdFile>, directory: bool) -> Result<(), Error> {
    let metadata = file.metadata().map_err(|_| Error::Unproved)?;
    let valid_kind = if directory {
        metadata.is_dir()
    } else {
        metadata.is_file()
    };
    if !valid_kind
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o077 != 0
        || parent
            .map(|dir| dir.metadata())
            .transpose()
            .map_err(|_| Error::Unproved)?
            .is_some_and(|dir| dir.dev() != metadata.dev())
    {
        return Err(Error::Forbidden);
    }
    Ok(())
}

fn open_at(
    parent: &StdFile,
    name: &CStr,
    flags: libc::c_int,
    mode: libc::mode_t,
) -> std::io::Result<StdFile> {
    let flags = flags | libc::O_CLOEXEC;
    #[cfg(target_os = "linux")]
    let fd = {
        // Linux also rejects same-device bind mounts (st_dev alone cannot).
        // Zero initialization sets all fields of this extensible kernel ABI.
        let mut how: libc::open_how = unsafe { std::mem::zeroed() };
        how.flags = flags as u64;
        how.mode = mode.into();
        how.resolve = libc::RESOLVE_BENEATH | libc::RESOLVE_NO_SYMLINKS | libc::RESOLVE_NO_XDEV;
        unsafe {
            libc::syscall(
                libc::SYS_openat2,
                parent.as_raw_fd(),
                name.as_ptr(),
                &how,
                std::mem::size_of_val(&how),
            ) as libc::c_int
        }
    };
    #[cfg(not(target_os = "linux"))]
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            flags,
            mode as libc::c_int,
        )
    };
    if fd < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        // openat/openat2 returned a new descriptor with close-on-exec.
        Ok(unsafe { StdFile::from_raw_fd(fd) })
    }
}

fn directory_at(parent: &StdFile, part: &CStr, create: bool) -> Result<Option<StdFile>, Error> {
    if create
        && unsafe { libc::mkdirat(parent.as_raw_fd(), part.as_ptr(), 0o700) } != 0
        && std::io::Error::last_os_error().kind() != ErrorKind::AlreadyExists
    {
        return Err(Error::Unproved);
    }
    checked_open_at(parent, part, DIRECTORY, true)
}

fn file_at(parent: &StdFile, name: &CStr) -> Result<Option<StdFile>, Error> {
    checked_open_at(parent, name, READ_FILE, false)
}

fn checked_open_at(
    parent: &StdFile,
    name: &CStr,
    flags: libc::c_int,
    directory: bool,
) -> Result<Option<StdFile>, Error> {
    match open_at(parent, name, flags, 0) {
        Ok(file) => {
            require_private(&file, Some(parent), directory)?;
            Ok(Some(file))
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(_) => Err(Error::Unproved),
    }
}

fn new_file_at(parent: &StdFile, name: &CStr) -> Result<StdFile, Error> {
    open_at(parent, name, NEW_FILE, 0o600).map_err(|_| Error::Unproved)
}

fn remove_file(parent: &StdFile, name: &CStr) -> Result<(), Error> {
    if file_at(parent, name)?.is_some() {
        unlink_at(parent, name, 0)?;
    }
    Ok(())
}

fn unlink_at(parent: &StdFile, name: &CStr, flags: libc::c_int) -> Result<(), Error> {
    // The single-component name resolves only under the opened parent.
    if unsafe { libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), flags) } != 0 {
        return Err(Error::Unproved);
    }
    Ok(())
}

fn rename_file(parent: &StdFile, from: &CStr, to: &CStr) -> Result<(), Error> {
    let fd = parent.as_raw_fd();
    if unsafe { libc::renameat(fd, from.as_ptr(), fd, to.as_ptr()) } != 0 {
        return Err(Error::Unproved);
    }
    Ok(())
}

fn last_parent(parents: &[StdFile]) -> &StdFile {
    parents.last().expect("backup locator has four parents")
}

fn sync(file: &StdFile) -> Result<(), Error> {
    file.sync_all().map_err(|_| Error::Unproved)
}

fn sync_parents(root: &StdFile, parents: &[StdFile]) -> Result<(), Error> {
    for parent in parents.iter().rev() {
        sync(parent)?;
    }
    sync(root)
}

async fn disk<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, Error> + Send + 'static,
) -> Result<T, Error> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| Error::Unproved)?
}

#[cfg(test)]
mod tests {
    use super::*;
    use age::secrecy::ExposeSecret;
    use std::{os::unix::fs::DirBuilderExt, path::PathBuf, process::Stdio};
    use tokio::{fs, io::AsyncReadExt, process::Command};

    fn private_directory(path: &Path) {
        std::fs::DirBuilder::new().mode(0o700).create(path).unwrap();
    }

    fn fixture() -> (PathBuf, Locator) {
        let path = std::env::temp_dir().join(format!("checklist-3i-c2c-{}", Uuid::new_v4()));
        private_directory(&path);
        let locator = Locator::new(
            "checklist-recovery",
            &format!(
                "system/backups/{}/database/{}",
                Uuid::new_v4(),
                Uuid::new_v4()
            ),
        )
        .unwrap();
        (path, locator)
    }

    #[allow(deprecated, reason = "Fleet and stock age use classic X25519 keys")]
    fn synthetic_identity() -> x25519::Identity {
        x25519::Identity::generate()
    }

    #[tokio::test]
    async fn recovery_artifact_is_stock_age_ciphertext() {
        let (path, locator) = fixture();
        let identity = synthetic_identity();
        let root =
            BackupRoot::new(open_private_directory(&path).unwrap(), identity.clone()).unwrap();
        let input = b"synthetic PostgreSQL backup contents".repeat(8192);
        let object = StoredObject {
            locator: locator.clone(),
            proof: FileProof::of(&input),
        };
        root.write(&locator, input.as_slice(), object.proof)
            .await
            .unwrap();
        root.verify(&object).await.unwrap();

        let file = path.join(locator.key());
        let ciphertext = fs::read(&file).await.unwrap();
        assert!(ciphertext.starts_with(b"age-encryption.org/v1\n"));
        assert!(!ciphertext.windows(35).any(|part| part == &input[..35]));
        let mut restored = Vec::new();
        root.read(&locator)
            .await
            .unwrap()
            .read_to_end(&mut restored)
            .await
            .unwrap();
        assert_eq!(restored, input);

        let wrong =
            BackupRoot::new(open_private_directory(&path).unwrap(), synthetic_identity()).unwrap();
        assert!(matches!(wrong.verify(&object).await, Err(Error::Unproved)));
        stock_age_decrypts(&file, &identity, &input).await;
        let wrong_proof = StoredObject {
            locator,
            proof: FileProof::of(&vec![b'x'; input.len()]),
        };
        assert!(matches!(
            root.verify(&wrong_proof).await,
            Err(Error::Unproved)
        ));

        let mut tampered = ciphertext;
        *tampered.last_mut().unwrap() ^= 1;
        fs::write(&file, &tampered).await.unwrap();
        assert!(matches!(root.verify(&object).await, Err(Error::Unproved)));
        fs::write(&file, &tampered[..tampered.len() - 64])
            .await
            .unwrap();
        assert!(matches!(root.verify(&object).await, Err(Error::Unproved)));
    }

    async fn stock_age_decrypts(file: &Path, identity: &x25519::Identity, expected: &[u8]) {
        let launched = Command::new("age")
            .args(["-d", "-i", "-"])
            .arg(file)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn();
        let mut age = match launched {
            Ok(age) => age,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                eprintln!("stock age unavailable");
                return;
            }
            Err(error) => panic!("stock age failed to start: {error}"),
        };
        let mut stdin = age.stdin.take().unwrap();
        stdin
            .write_all(identity.to_string().expose_secret().as_bytes())
            .await
            .unwrap();
        stdin.write_all(b"\n").await.unwrap();
        drop(stdin);
        let decrypted =
            tokio::time::timeout(std::time::Duration::from_secs(10), age.wait_with_output())
                .await
                .unwrap()
                .unwrap();
        assert!(decrypted.status.success());
        assert_eq!(decrypted.stdout, expected);
    }

    #[tokio::test]
    async fn recovery_stays_on_the_open_directory_after_path_replacement() {
        let (path, locator) = fixture();
        let root_path = path.join("original");
        let moved = path.join("moved");
        private_directory(&root_path);
        let directory = open_private_directory(&root_path).unwrap();
        let flags = unsafe { libc::fcntl(directory.as_raw_fd(), libc::F_GETFD) };
        assert_eq!(
            unsafe {
                libc::fcntl(
                    directory.as_raw_fd(),
                    libc::F_SETFD,
                    flags & !libc::FD_CLOEXEC,
                )
            },
            0
        );
        let key = path.join("synthetic-identity");
        OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&key)
            .unwrap()
            .write_all(synthetic_identity().to_string().expose_secret().as_bytes())
            .unwrap();
        let root = BackupRoot::from_fd(directory.into(), &key).unwrap();
        assert_ne!(
            unsafe { libc::fcntl(root.directory.as_raw_fd(), libc::F_GETFD) } & libc::FD_CLOEXEC,
            0
        );

        fs::rename(&root_path, &moved).await.unwrap();
        private_directory(&root_path);
        let input = b"synthetic managed object";
        root.write(&locator, input.as_slice(), FileProof::of(input))
            .await
            .unwrap();
        assert!(moved.join(locator.key()).is_file());
        assert!(!root_path.join("system").exists());
        let mut restored = Vec::new();
        root.read(&locator)
            .await
            .unwrap()
            .read_to_end(&mut restored)
            .await
            .unwrap();
        assert_eq!(restored, input);
        root.remove(&locator).await.unwrap();
        assert!(root.absent(&locator).await.unwrap());
    }

    #[tokio::test]
    async fn recovery_rejects_symlink_descendants_and_writes_exact_ready_marker() {
        let (path, locator) = fixture();
        let root_path = path.join("root");
        let outside = path.join("outside");
        private_directory(&root_path);
        private_directory(&outside);
        std::os::unix::fs::symlink(&outside, root_path.join("system")).unwrap();
        let root = BackupRoot::new(
            open_private_directory(&root_path).unwrap(),
            synthetic_identity(),
        )
        .unwrap();
        let input = b"synthetic";
        assert!(
            root.write(&locator, &input[..], FileProof::of(input))
                .await
                .is_err()
        );
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);
        publish_ready(&outside).unwrap();
        assert_eq!(fs::read(outside.join("ready")).await.unwrap(), b"ready\n");
        assert!(!outside.join("ready.pending").exists());
    }

    #[tokio::test]
    async fn recovery_retry_replaces_only_encrypted_staging() {
        let (path, locator) = fixture();
        let root =
            BackupRoot::new(open_private_directory(&path).unwrap(), synthetic_identity()).unwrap();
        let input = b"synthetic backup artifact".repeat(8192);
        let expected = FileProof::of(&input);
        assert!(matches!(
            root.write(&locator, &input[..input.len() - 1], expected)
                .await,
            Err(Error::Unproved)
        ));
        let target = path.join(locator.key());
        assert!(!target.exists());
        let pending = target.with_extension("pending");
        assert!(
            !pending.exists(),
            "an orderly failed copy retires its partial"
        );
        // Model a process stop, where destructors did not run.
        let mut interrupted = File::from_std(
            new_file_at(
                &open_private_directory(target.parent().unwrap()).unwrap(),
                &BackupKey::new(&locator).unwrap().pending,
            )
            .unwrap(),
        );
        {
            let mut stream = root.spool_writer(&mut interrupted).await.unwrap();
            stream.write_all(&input[..65_536]).await.unwrap();
            stream.flush().await.unwrap();
        }
        interrupted.sync_all().await.unwrap();
        let ciphertext = fs::read(&pending).await.unwrap();
        assert!(ciphertext.starts_with(b"age-encryption.org/v1\n"));
        assert!(!ciphertext.windows(24).any(|part| part == &input[..24]));

        root.write(&locator, input.as_slice(), expected)
            .await
            .unwrap();
        assert!(!pending.exists());
        root.verify(&StoredObject {
            locator,
            proof: expected,
        })
        .await
        .unwrap();
    }
}
