use crate::{Error, Res, unproved};
use checklist_object_operations::backups::FileProof;
use std::io::{self, ErrorKind};
use std::pin::Pin;
use std::task::{Context, Poll, ready};
use tokio::io::{AsyncRead, AsyncReadExt, BufReader, ReadBuf};

/// Streaming SHA-256 and exact-length verifier wrapping an `AsyncRead`.
/// Enforces an upper byte bound on every read so a forged/oversized stream
/// fails immediately without reading past `expected.bytes`.
pub struct VerifiedReader<R> {
    inner: R,
    hash: ring::digest::Context,
    bytes: u64,
    expected: FileProof,
}

impl<R> VerifiedReader<R> {
    pub fn new(inner: R, expected: FileProof) -> Self {
        Self {
            inner,
            hash: ring::digest::Context::new(&ring::digest::SHA256),
            bytes: 0,
            expected,
        }
    }
}

impl<R: AsyncRead + Unpin> AsyncRead for VerifiedReader<R> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        ready!(Pin::new(&mut self.inner).poll_read(cx, buf))?;
        let added = &buf.filled()[before..];
        let Some(total) = self.bytes.checked_add(added.len() as u64) else {
            return Poll::Ready(Err(ErrorKind::InvalidData.into()));
        };
        if total > self.expected.bytes {
            return Poll::Ready(Err(ErrorKind::InvalidData.into()));
        }
        self.bytes = total;
        self.hash.update(added);
        Poll::Ready(Ok(()))
    }
}

pub async fn finish_verified<R: AsyncRead + Unpin>(
    mut input: BufReader<VerifiedReader<R>>,
) -> Res<()> {
    let mut drain = vec![0u8; 64 * 1024];
    loop {
        let n = input.read(&mut drain).await.map_err(unproved)?;
        if n == 0 {
            break;
        }
    }
    let reader = input.into_inner();
    if reader.bytes != reader.expected.bytes
        || reader.hash.finish().as_ref() != reader.expected.sha256
    {
        return Err(Error::Unproved);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn verified_reader_accepts_exact_proof_and_rejects_tamper_or_overflow() {
        let data = b"line1\nline2\n".repeat(1024);
        let proof = FileProof::of(&data);
        let reader = BufReader::new(VerifiedReader::new(&data[..], proof));
        finish_verified(reader).await.unwrap();

        let mut bad = data.clone();
        bad[10] ^= 1;
        let bad_reader = BufReader::new(VerifiedReader::new(&bad[..], proof));
        assert!(matches!(
            finish_verified(bad_reader).await,
            Err(Error::Unproved)
        ));

        let short_reader = BufReader::new(VerifiedReader::new(&data[..data.len() - 1], proof));
        assert!(matches!(
            finish_verified(short_reader).await,
            Err(Error::Unproved)
        ));

        let mut extra = data;
        extra.push(b'\n');
        let extra_reader = BufReader::new(VerifiedReader::new(&extra[..], proof));
        assert!(matches!(
            finish_verified(extra_reader).await,
            Err(Error::Unproved)
        ));
    }
}
