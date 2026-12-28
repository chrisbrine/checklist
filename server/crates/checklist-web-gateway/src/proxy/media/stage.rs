use super::{BAD_GATEWAY, request::Range};
use axum::{body::Bytes, http::StatusCode};
use checklist_domain::browser_media::{FORMAT_BYTES, Lease};
use ring::digest::{Context, SHA256};
use std::{
    fs::{DirBuilder, File, OpenOptions},
    io::{self, ErrorKind, Read, Seek, SeekFrom, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::{sync::OwnedSemaphorePermit, task::spawn_blocking, time::timeout};

pub(super) const CHUNK: usize = 64 * 1024;

pub(super) struct Spool {
    dir: PathBuf,
    _directory: File,
}

impl Spool {
    pub(super) fn open(path: &Path) -> crate::Result<Self> {
        if let Err(error) = DirBuilder::new().mode(0o700).create(path)
            && error.kind() != ErrorKind::AlreadyExists
        {
            return Err(crate::Failure("cannot create media spool directory"));
        }
        let directory = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY)
            .open(path)
            .map_err(|_| crate::Failure("cannot open media spool directory"))?;
        let metadata = directory
            .metadata()
            .map_err(|_| crate::Failure("cannot check media spool mode"))?;
        if metadata.permissions().mode() & 0o7777 != 0o700 {
            return Err(crate::Failure("incorrect media spool mode"));
        }
        let spool = Self {
            dir: path.to_owned(),
            _directory: directory,
        };
        create_in(&spool.dir)
            .map_err(|_| crate::Failure("media spool does not support unnamed files"))?;
        Ok(spool)
    }

    async fn create_async(&self) -> io::Result<File> {
        let dir = self.dir.clone();
        spawn_blocking(move || create_in(&dir))
            .await
            .map_err(io::Error::other)?
    }
}

#[cfg(target_os = "linux")]
fn create_in(dir: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_TMPFILE | libc::O_EXCL)
        .open(dir)
}

#[cfg(not(target_os = "linux"))]
fn create_in(dir: &Path) -> io::Result<File> {
    let path = dir.join(format!(".stage-{}", uuid::Uuid::new_v4()));
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    std::fs::remove_file(path)?;
    Ok(file)
}

pub(super) struct Verified {
    data: Data,
    remaining: u64,
    pub prefix: Vec<u8>,
    _charge: Arc<OwnedSemaphorePermit>,
}

enum Data {
    Memory(Vec<u8>),
    Sealed(Bytes),
    Spool(Option<SpoolWriter>),
    File(Option<ChargedFile>),
}

struct SpoolWriter {
    file: ChargedFile,
    pending: Vec<u8>,
}

struct ChargedFile {
    file: File,
    _charge: Arc<OwnedSemaphorePermit>,
}

pub(super) async fn verify(
    mut response: reqwest::Response,
    lease: &Lease,
    range: Option<Range>,
    spool: &Spool,
    charge: OwnedSemaphorePermit,
) -> Result<Verified, StatusCode> {
    let charge = Arc::new(charge);
    let mut data = match range {
        Some(_) => Data::Memory(Vec::with_capacity(lease.length as usize)),
        None => Data::Spool(Some(SpoolWriter {
            file: ChargedFile {
                file: spool.create_async().await.map_err(|_| BAD_GATEWAY)?,
                _charge: charge.clone(),
            },
            pending: Vec::with_capacity(CHUNK),
        })),
    };
    let expected = lease.chunk_sha256.as_deref().unwrap_or(&lease.sha256);
    let prefix = pump(&mut response, &mut data, lease.length, expected).await?;
    let data = data.seal().await.map_err(|_| BAD_GATEWAY)?;
    let prefix = verified_prefix(prefix, lease, range)?;
    Ok(Verified {
        data,
        remaining: lease.length,
        prefix,
        _charge: charge,
    })
}

async fn pump(
    response: &mut reqwest::Response,
    data: &mut Data,
    length: u64,
    digest: &str,
) -> Result<Vec<u8>, StatusCode> {
    let mut prefix = Vec::with_capacity(FORMAT_BYTES);
    let mut hash = Context::new(&SHA256);
    let mut bytes = 0u64;
    while let Some(chunk) = timeout(crate::transport::WRITE_TIME, response.chunk())
        .await
        .map_err(|_| BAD_GATEWAY)?
        .map_err(|_| BAD_GATEWAY)?
    {
        bytes = bytes
            .checked_add(chunk.len() as u64)
            .filter(|&count| count <= length)
            .ok_or(BAD_GATEWAY)?;
        hash.update(&chunk);
        prefix.extend_from_slice(&chunk[..(FORMAT_BYTES - prefix.len()).min(chunk.len())]);
        data.write(chunk).await.map_err(|_| BAD_GATEWAY)?;
    }
    let actual = hash.finish();
    if bytes != length || !check_digest(digest, actual.as_ref()) {
        return Err(BAD_GATEWAY);
    }
    Ok(prefix)
}

fn verified_prefix(
    mut prefix: Vec<u8>,
    lease: &Lease,
    range: Option<Range>,
) -> Result<Vec<u8>, StatusCode> {
    match &lease.format_prefix {
        Some(head) => {
            if range.is_some_and(|r| r.start == 0) && !head.starts_with(&prefix) {
                return Err(BAD_GATEWAY);
            }
            prefix.clone_from(head);
        }
        None if range.is_some_and(|r| r.start > 0) => prefix.clear(),
        None => {}
    }
    Ok(prefix)
}

fn check_digest(hex: &str, digest: &[u8]) -> bool {
    hex.len() == digest.len() * 2
        && digest
            .iter()
            .enumerate()
            .all(|(index, b)| u8::from_str_radix(&hex[index * 2..index * 2 + 2], 16) == Ok(*b))
}

impl Data {
    async fn write(&mut self, bytes: Bytes) -> io::Result<()> {
        match self {
            Self::Memory(buffer) => buffer.extend_from_slice(&bytes),
            Self::Spool(slot) => {
                let writer = slot.take().ok_or(ErrorKind::Other)?;
                *slot = Some(stage_chunk(writer, bytes).await?);
            }
            Self::Sealed(_) | Self::File(_) => return Err(ErrorKind::Other.into()),
        }
        Ok(())
    }

    async fn seal(self) -> io::Result<Self> {
        match self {
            Self::Memory(buffer) => Ok(Self::Sealed(Bytes::from(buffer))),
            Self::Spool(Some(writer)) => Ok(Self::File(Some(finish_spool(writer).await?))),
            _ => Err(ErrorKind::Other.into()),
        }
    }
}

impl Verified {
    pub(super) async fn next(&mut self) -> io::Result<Option<Bytes>> {
        if self.remaining == 0 {
            return Ok(None);
        }
        let length = self.remaining.min(CHUNK as u64) as usize;
        self.remaining -= length as u64;
        let bytes = match &mut self.data {
            Data::File(slot) => {
                let file = slot.take().ok_or(ErrorKind::Other)?;
                let (file, bytes) = read_spool(file, length).await?;
                *slot = Some(file);
                bytes
            }
            Data::Sealed(bytes) => bytes.split_to(length),
            Data::Memory(_) | Data::Spool(_) => return Err(ErrorKind::Other.into()),
        };
        Ok(Some(bytes))
    }
}

async fn stage_chunk(mut writer: SpoolWriter, bytes: Bytes) -> io::Result<SpoolWriter> {
    if writer.pending.is_empty() && bytes.len() >= CHUNK {
        writer.file = write_spool(writer.file, bytes).await?;
        return Ok(writer);
    }
    writer.pending.extend_from_slice(&bytes);
    if writer.pending.len() >= CHUNK {
        return flush_spool(writer).await;
    }
    Ok(writer)
}

async fn write_spool(mut writer: ChargedFile, bytes: Bytes) -> io::Result<ChargedFile> {
    spawn_blocking(move || {
        writer.file.write_all(&bytes)?;
        Ok(writer)
    })
    .await
    .map_err(io::Error::other)?
}

async fn flush_spool(mut writer: SpoolWriter) -> io::Result<SpoolWriter> {
    spawn_blocking(move || {
        writer.file.file.write_all(&writer.pending)?;
        writer.pending.clear();
        Ok(writer)
    })
    .await
    .map_err(io::Error::other)?
}

async fn finish_spool(mut writer: SpoolWriter) -> io::Result<ChargedFile> {
    spawn_blocking(move || {
        if !writer.pending.is_empty() {
            writer.file.file.write_all(&writer.pending)?;
        }
        writer.file.file.seek(SeekFrom::Start(0))?;
        Ok(writer.file)
    })
    .await
    .map_err(io::Error::other)?
}

async fn read_spool(mut file: ChargedFile, length: usize) -> io::Result<(ChargedFile, Bytes)> {
    spawn_blocking(move || {
        let mut bytes = vec![0; length];
        file.file.read_exact(&mut bytes)?;
        Ok((file, Bytes::from(bytes)))
    })
    .await
    .map_err(io::Error::other)?
}
