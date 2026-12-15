use super::{Error, FileProof, Res, StdFile, finish, unproved};
use age::{Decryptor, Encryptor, stream::StreamWriter, x25519};
use futures_util::io::{self, AsyncWriteExt as _};
use ring::digest;
use std::io::{BufReader, BufWriter, ErrorKind, Read, Write};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::task::{Context as Cx, Poll, ready};
use std::{iter::once, pin::Pin};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::{fs::File, sync::mpsc};

const AGE_HEADER_LIMIT: usize = 4096;
pub(super) const IO_BUFFER_BYTES: usize = 64 * 1024;
type IoRes<T> = std::io::Result<T>;
type PollIo<T> = Poll<IoRes<T>>;

pub(super) fn verify_age_file(id: &x25519::Identity, file: &StdFile, exp: FileProof) -> Res<()> {
    let bounded = BoundedRead::new(file);
    let done = bounded.done.clone();
    let dec = Decryptor::new_buffered(BufReader::with_capacity(IO_BUFFER_BYTES, bounded))
        .map_err(unproved)?;
    done.store(true, Ordering::Relaxed);
    let mut s = dec
        .decrypt(once(id as &dyn age::Identity))
        .map_err(unproved)?;
    let mut hash = digest::Context::new(&digest::SHA256);
    let (mut rem, mut buf) = (exp.bytes, vec![0u8; IO_BUFFER_BYTES]);
    while rem > 0 {
        let cap = rem.min(IO_BUFFER_BYTES as u64) as usize;
        let n = s.read(&mut buf[..cap]).map_err(unproved)?;
        if n == 0 {
            return Err(Error::Unproved);
        }
        rem -= n as u64;
        hash.update(&buf[..n]);
    }
    if s.read(&mut [0]).map_err(unproved)? != 0 || finish(hash.finish()) != exp.sha256 {
        return Err(Error::Unproved);
    }
    Ok(())
}
pub(super) fn encrypt_bytes(rec: &dyn age::Recipient, file: &StdFile, data: &[u8]) -> Res<()> {
    encrypt_with(rec, file, |w| w.write_all(data).map_err(unproved))
}
pub(super) fn encrypt_stream(
    rec: &dyn age::Recipient,
    file: &StdFile,
    rx: mpsc::Receiver<Vec<u8>>,
    rem: u64,
) -> Res<()> {
    encrypt_with(rec, file, |w| write_channel(w, rx, rem))
}
fn encrypt_with(
    rec: &dyn age::Recipient,
    file: &StdFile,
    write: impl FnOnce(&mut StreamWriter<BufWriter<&StdFile>>) -> Res<()>,
) -> Res<()> {
    let enc = Encryptor::with_recipients(once(rec)).map_err(unproved)?;
    let out = BufWriter::with_capacity(IO_BUFFER_BYTES, file);
    let mut w = enc.wrap_output(out).map_err(unproved)?;
    write(&mut w)?;
    w.finish().map_err(unproved)?.flush().map_err(unproved)
}
fn write_channel(
    w: &mut StreamWriter<BufWriter<&StdFile>>,
    mut rx: mpsc::Receiver<Vec<u8>>,
    mut rem: u64,
) -> Res<()> {
    loop {
        let chunk = rx.blocking_recv().ok_or(Error::Unproved)?;
        if chunk.is_empty() {
            return (rem == 0).then_some(()).ok_or(Error::Unproved);
        }
        rem = rem.checked_sub(chunk.len() as u64).ok_or(Error::Unproved)?;
        w.write_all(&chunk).map_err(unproved)?;
    }
}
pub(super) async fn async_decrypt_reader(
    id: &x25519::Identity,
    f: File,
) -> Res<impl AsyncRead + Unpin + use<>> {
    let bounded = BoundedRead::new(f);
    let done = bounded.done.clone();
    let input = io::BufReader::with_capacity(IO_BUFFER_BYTES, bounded);
    let dec = Decryptor::new_async_buffered(input)
        .await
        .map_err(unproved)?;
    done.store(true, Ordering::Relaxed);
    Ok(TokioIo(
        dec.decrypt_async(once(id as &dyn age::Identity))
            .map_err(unproved)?,
    ))
}
pub(super) async fn async_encrypt_writer<'a>(
    rec: &dyn age::Recipient,
    file: &'a mut File,
) -> Res<impl AsyncWrite + Unpin + use<'a>> {
    let enc = Encryptor::with_recipients(once(rec)).map_err(unproved)?;
    let out = io::BufWriter::with_capacity(IO_BUFFER_BYTES, FuturesWrite(file));
    let mut stream = enc.wrap_async_output(out).await.map_err(unproved)?;
    stream.flush().await.map_err(unproved)?;
    Ok(TokioIo(stream))
}
struct BoundedRead<R> {
    inner: R,
    done: Arc<AtomicBool>,
    rem: usize,
}
impl<R> BoundedRead<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            done: Arc::new(AtomicBool::new(false)),
            rem: AGE_HEADER_LIMIT,
        }
    }
    fn limit(&self, len: usize) -> IoRes<usize> {
        match (self.done.load(Ordering::Relaxed), self.rem) {
            (true, _) => Ok(len),
            (false, 0) => Err(ErrorKind::InvalidData.into()),
            (false, rem) => Ok(len.min(rem)),
        }
    }
    fn note(&mut self, n: usize) {
        if !self.done.load(Ordering::Relaxed) {
            self.rem -= n;
        }
    }
}
impl<R: Read> Read for BoundedRead<R> {
    fn read(&mut self, buf: &mut [u8]) -> IoRes<usize> {
        let cap = self.limit(buf.len())?;
        let n = self.inner.read(&mut buf[..cap])?;
        self.note(n);
        Ok(n)
    }
}
impl<R: AsyncRead + Unpin> io::AsyncRead for BoundedRead<R> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Cx<'_>, buf: &mut [u8]) -> PollIo<usize> {
        let cap = self.limit(buf.len())?;
        let mut rb = ReadBuf::new(&mut buf[..cap]);
        ready!(Pin::new(&mut self.inner).poll_read(cx, &mut rb))?;
        let n = rb.filled().len();
        self.note(n);
        Poll::Ready(Ok(n))
    }
}
struct FuturesWrite<'a>(&'a mut File);
impl io::AsyncWrite for FuturesWrite<'_> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Cx<'_>, b: &[u8]) -> PollIo<usize> {
        Pin::new(&mut *self.0).poll_write(cx, b)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Cx<'_>) -> PollIo<()> {
        Pin::new(&mut *self.0).poll_flush(cx)
    }
    fn poll_close(mut self: Pin<&mut Self>, cx: &mut Cx<'_>) -> PollIo<()> {
        Pin::new(&mut *self.0).poll_shutdown(cx)
    }
}
struct TokioIo<T>(T);
impl<T: io::AsyncRead + Unpin> AsyncRead for TokioIo<T> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Cx<'_>, b: &mut ReadBuf<'_>) -> PollIo<()> {
        let n = ready!(Pin::new(&mut self.0).poll_read(cx, b.initialize_unfilled()))?;
        b.advance(n);
        Poll::Ready(Ok(()))
    }
}
impl<T: io::AsyncWrite + Unpin> AsyncWrite for TokioIo<T> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Cx<'_>, b: &[u8]) -> PollIo<usize> {
        Pin::new(&mut self.0).poll_write(cx, b)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Cx<'_>) -> PollIo<()> {
        Pin::new(&mut self.0).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Cx<'_>) -> PollIo<()> {
        Pin::new(&mut self.0).poll_close(cx)
    }
}
