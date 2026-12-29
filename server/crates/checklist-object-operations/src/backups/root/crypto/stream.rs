use super::{Error, IO_BUFFER_BYTES, Res, open_decryptor, unproved};
use crate::backups::root::disk::evict_page_cache;
use age::{Encryptor, x25519};
use checklist_store_media_inspection::s3_key::copy_stream_buffered;
use std::io::{self, BufWriter, ErrorKind, Read, Write};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::{future::Future, iter::once, marker::PhantomData, pin::Pin, task::*};
use tokio::io::{
    AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream, ReadBuf, duplex,
};
use tokio::{fs::File, runtime::Handle, sync::oneshot};
type IoRes<T> = io::Result<T>;
type PollIo<T> = Poll<IoRes<T>>;
struct Pipe(DuplexStream, Handle);
impl Read for Pipe {
    fn read(&mut self, buf: &mut [u8]) -> IoRes<usize> {
        self.1.block_on(self.0.read(buf))
    }
}
impl Write for Pipe {
    fn write(&mut self, buf: &[u8]) -> IoRes<usize> {
        self.1.block_on(self.0.write(buf))
    }
    fn flush(&mut self) -> IoRes<()> {
        self.1.block_on(self.0.flush())
    }
}
struct BlockingPipe<'a>(
    Option<DuplexStream>,
    Arc<AtomicBool>,
    Option<oneshot::Receiver<IoRes<()>>>,
    PhantomData<&'a mut File>,
);
impl BlockingPipe<'_> {
    fn poll_done(&mut self, cx: &mut Context<'_>) -> PollIo<()> {
        let Some(rx) = self.2.as_mut() else {
            return Poll::Ready(Ok(()));
        };
        let res = ready!(Pin::new(rx).poll(cx));
        self.2 = None;
        Poll::Ready(res.unwrap_or_else(|_| Err(ErrorKind::BrokenPipe.into())))
    }
}
impl AsyncRead for BlockingPipe<'_> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        out: &mut ReadBuf<'_>,
    ) -> PollIo<()> {
        let before = out.filled().len();
        if out.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        if let Some(c) = self.0.as_mut() {
            ready!(Pin::new(c).poll_read(cx, out))?;
        }
        if out.filled().len() > before {
            return Poll::Ready(Ok(()));
        }
        self.poll_done(cx)
    }
}
impl AsyncWrite for BlockingPipe<'_> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, src: &[u8]) -> PollIo<usize> {
        match self.0.as_mut() {
            Some(c) => Pin::new(c).poll_write(cx, src),
            None => Poll::Ready(Err(ErrorKind::BrokenPipe.into())),
        }
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> PollIo<()> {
        match self.0.as_mut() {
            Some(c) => Pin::new(c).poll_flush(cx),
            None => Poll::Ready(Ok(())),
        }
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> PollIo<()> {
        self.1.store(true, Ordering::Release);
        self.0.take();
        self.poll_done(cx)
    }
}
async fn spawn_pipe<'a, F>(work: F) -> Res<BlockingPipe<'a>>
where
    F: FnOnce(Pipe, Arc<AtomicBool>, oneshot::Sender<Res<()>>) -> IoRes<()> + Send + 'static,
{
    let (handle, (client, server)) = (Handle::current(), duplex(2 * IO_BUFFER_BYTES));
    let ((init_tx, init_rx), (done_tx, done_rx)) = (oneshot::channel(), oneshot::channel());
    let fin = Arc::new(AtomicBool::new(false));
    let fin_w = fin.clone();
    tokio::task::spawn_blocking(move || {
        let _ = done_tx.send(work(Pipe(server, handle), fin_w, init_tx));
    });
    init_rx.await.map_err(unproved)??;
    Ok(BlockingPipe(Some(client), fin, Some(done_rx), PhantomData))
}
pub(in crate::backups::root) async fn blocking_decrypt_reader(
    id: Arc<x25519::Identity>,
    file: File,
) -> Res<impl AsyncRead + Unpin + use<>> {
    let std_file = file.into_std().await;
    spawn_pipe(move |mut pipe, _, init_tx| {
        let Ok(mut stream) = open_decryptor(&id, &std_file, IO_BUFFER_BYTES) else {
            let _ = init_tx.send(Err(Error::Unproved));
            return Ok(());
        };
        if init_tx.send(Ok(())).is_err() {
            return Ok(());
        }
        let res = copy_stream_buffered(&mut stream, &mut pipe, IO_BUFFER_BYTES);
        evict_page_cache(&std_file);
        res
    })
    .await
}
pub(in crate::backups::root) async fn blocking_encrypt_writer<'a>(
    rec: Arc<dyn age::Recipient + Send + Sync>,
    file: &'a mut File,
) -> Res<impl AsyncWrite + Unpin + use<'a>> {
    let dup = file.try_clone().await.map_err(unproved)?.into_std().await;
    spawn_pipe(move |mut pipe, fin, init_tx| {
        let enc = Encryptor::with_recipients(once(rec.as_ref() as &dyn age::Recipient)).ok();
        let out = BufWriter::with_capacity(IO_BUFFER_BYTES, dup);
        let Some(mut w) = enc.and_then(|e| e.wrap_output(out).ok()) else {
            let _ = init_tx.send(Err(Error::Unproved));
            return Ok(());
        };
        if w.flush().is_err() || init_tx.send(Ok(())).is_err() {
            return Ok(());
        }
        copy_stream_buffered(&mut pipe, &mut w, IO_BUFFER_BYTES)?;
        if fin.load(Ordering::Acquire) {
            w.finish().and_then(|mut w| w.flush())
        } else {
            w.flush()
        }
    })
    .await
}
