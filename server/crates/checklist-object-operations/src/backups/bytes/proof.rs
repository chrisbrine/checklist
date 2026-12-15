use super::{Error, Locator};
use crate::backend::ObjectProof;
use ring::digest;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileProof {
    pub bytes: u64,
    pub sha256: [u8; 32],
}
impl From<FileProof> for ObjectProof {
    fn from(v: FileProof) -> Self {
        Self {
            bytes: v.bytes,
            sha256: v.sha256,
        }
    }
}
impl FileProof {
    pub fn of(bytes: &[u8]) -> Self {
        let sha256 = finish(digest::digest(&digest::SHA256, bytes));
        Self {
            bytes: bytes.len() as u64,
            sha256,
        }
    }
}
#[derive(Clone, Serialize, Deserialize)]
pub struct StoredObject {
    pub locator: Locator,
    pub proof: FileProof,
}
pub(in crate::backups) async fn copy_verified(
    mut r: impl AsyncRead + Unpin,
    mut w: impl AsyncWrite + Unpin,
    exp: FileProof,
) -> Result<(), Error> {
    let err = |_| Error::Unproved;
    let mut hash = digest::Context::new(&digest::SHA256);
    let (mut rem, mut buf) = (exp.bytes, vec![0; 64 * 1024]);
    while rem > 0 {
        let cap = rem.min(buf.len() as u64) as usize;
        let size = r.read(&mut buf[..cap]).await.map_err(err)?;
        if size == 0 {
            return Err(Error::Unproved);
        }
        rem -= size as u64;
        hash.update(&buf[..size]);
        w.write_all(&buf[..size]).await.map_err(err)?;
    }
    if r.read(&mut [0]).await.map_err(err)? != 0 || finish(hash.finish()) != exp.sha256 {
        return Err(Error::Unproved);
    }
    w.flush().await.map_err(err)
}
pub(in crate::backups) fn finish(digest: digest::Digest) -> [u8; 32] {
    digest.as_ref().try_into().expect("SHA-256")
}
pub(super) fn encoded_route(locator: &Locator) -> String {
    use std::fmt::Write;
    let mut path = format!("{}/", locator.bucket());
    for b in locator.key().bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) {
            path.push(char::from(b));
        } else {
            write!(&mut path, "%{b:02X}").expect("write to string");
        }
    }
    path
}
