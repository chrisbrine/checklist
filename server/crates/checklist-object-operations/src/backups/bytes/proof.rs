use super::{Error, Locator};
use crate::backend::ObjectProof;
use ring::digest;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileProof {
    pub bytes: u64,
    pub sha256: [u8; 32],
}

impl From<FileProof> for ObjectProof {
    fn from(value: FileProof) -> Self {
        Self {
            bytes: value.bytes,
            sha256: value.sha256,
        }
    }
}

impl FileProof {
    pub fn of(bytes: &[u8]) -> Self {
        Self {
            bytes: bytes.len() as u64,
            sha256: finish(digest::digest(&digest::SHA256, bytes)),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct StoredObject {
    pub locator: Locator,
    pub proof: FileProof,
}

pub(in crate::backups) async fn copy_verified(
    mut reader: impl tokio::io::AsyncRead + Unpin,
    mut writer: impl tokio::io::AsyncWrite + Unpin,
    expected: FileProof,
) -> Result<(), Error> {
    let mut hash = digest::Context::new(&digest::SHA256);
    let mut remaining = expected.bytes;
    let mut buffer = vec![0; 64 * 1024];
    while remaining > 0 {
        let limit = remaining.min(buffer.len() as u64) as usize;
        let size = reader
            .read(&mut buffer[..limit])
            .await
            .map_err(|_| Error::Unproved)?;
        if size == 0 {
            return Err(Error::Unproved);
        }
        remaining -= size as u64;
        hash.update(&buffer[..size]);
        writer
            .write_all(&buffer[..size])
            .await
            .map_err(|_| Error::Unproved)?;
    }
    if reader.read(&mut [0]).await.map_err(|_| Error::Unproved)? != 0
        || finish(hash.finish()) != expected.sha256
    {
        return Err(Error::Unproved);
    }
    writer.flush().await.map_err(|_| Error::Unproved)
}

pub(super) fn finish(digest: digest::Digest) -> [u8; 32] {
    digest.as_ref().try_into().expect("SHA-256")
}

pub async fn read_proof(mut file: impl tokio::io::AsyncRead + Unpin) -> Result<FileProof, Error> {
    let mut hash = digest::Context::new(&digest::SHA256);
    let mut bytes = 0u64;
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let count = file.read(&mut buffer).await.map_err(|_| Error::Unproved)?;
        if count == 0 {
            break;
        }
        bytes = bytes.checked_add(count as u64).ok_or(Error::Unproved)?;
        hash.update(&buffer[..count]);
    }
    Ok(FileProof {
        bytes,
        sha256: finish(hash.finish()),
    })
}
