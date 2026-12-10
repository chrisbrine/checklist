use super::{CHUNK_BYTES, Error};
use rustls::{ServerConfig, ServerConnection};
use std::{
    io::{self, BufRead, Read, Write},
    ops::Range,
    os::fd::{AsRawFd, RawFd},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, ReadBuf},
    net::TcpStream,
    time::Instant,
};

#[cfg(test)]
mod tests;

const SOCKET_BYTES: usize = 10 * 1024;
const GARAGE_PUT_PENDING: usize = 18 * 1024;
#[cfg(test)]
pub(super) static PEAK_OUTPUT: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

const TLS_BYTES: usize = CHUNK_BYTES + 64;
// Linux include/net/tcp_states.h.
const TCP_CLOSE: u8 = 7;
const TCP_CLOSE_WAIT: u8 = 8;

#[derive(Clone, Copy)]
pub(super) enum Drain {
    Application,
    CloseNotify,
}

pub(super) struct Socket {
    stream: TcpStream,
    output_limit: usize,
}

impl Socket {
    pub(super) fn new(stream: TcpStream) -> Result<Self, Error> { Self::with_output_limit(stream, SOCKET_BYTES) }
    pub(super) fn garage(stream: TcpStream, put: bool) -> Result<Self, Error> {
        Self::with_output_limit(stream, if put { GARAGE_PUT_PENDING } else { SOCKET_BYTES })
    }

    fn with_output_limit(stream: TcpStream, output_limit: usize) -> Result<Self, Error> {
        stream.set_nodelay(true).map_err(|_| Error::Closed)?;
        let socket = Self { stream, output_limit };
        set_socket(socket.fd(), libc::SO_SNDBUF, &((output_limit / 2) as libc::c_int))?;
        // Arm abortive close before the first possible socket send. An authority
        // failure, timeout or lost task can then discard unsent data on drop.
        socket.linger(true)?;
        // Fail closed on kernels where the output queue cannot be inspected.
        socket.pending()?;
        Ok(socket)
    }

    fn linger(&self, abort: bool) -> Result<(), Error> {
        set_socket(
            self.fd(),
            libc::SO_LINGER,
            &libc::linger {
                l_onoff: i32::from(abort),
                l_linger: 0,
            },
        )
    }

    fn fd(&self) -> RawFd {
        self.stream.as_raw_fd()
    }
    fn pending(&self) -> Result<usize, Error> {
        pending(self.fd())
    }
    pub(super) async fn wait_output(&self) -> Result<(), Error> {
        self.wait_output_for(TLS_BYTES).await
    }
    pub(super) fn has_output_room(&self) -> Result<bool, Error> {
        Ok(self.pending()? <= self.output_limit.saturating_sub(TLS_BYTES))
    }
    pub(super) async fn wait_readable(&self) -> Result<(), Error> {
        self.stream.readable().await.map_err(|_| Error::Backend)
    }
    pub(super) fn try_read(&self, buf: &mut [u8]) -> Result<Option<usize>, Error> {
        match self.stream.try_read(buf) {
            Ok(n) => Ok(Some(n)),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(None),
            Err(_) => Err(Error::Backend),
        }
    }

    pub(super) async fn wait_output_for(&self, bytes: usize) -> Result<(), Error> {
        let allowance = self
            .output_limit
            .checked_sub(bytes)
            .ok_or(Error::Unavailable)?;
        while self.pending()? > allowance {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        self.stream.writable().await.map_err(|_| Error::Closed)
    }

    pub(super) async fn wait_drained(&self, drain: Drain) -> Result<(), Error> {
        while self.pending()? != 0 {
            require_drain(tcp_state(self.fd())?, drain)?;
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        Ok(())
    }

    fn try_bounded(&self, buf: &[u8]) -> io::Result<usize> {
        let pending = self.pending().map_err(io::Error::other)?;
        let bytes = buf.len().min(self.output_limit.saturating_sub(pending));
        if bytes == 0 {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let result = self.stream.try_write(&buf[..bytes]);
        #[cfg(test)]
        if let Ok(n) = result {
            PEAK_OUTPUT.fetch_max(pending + n, std::sync::atomic::Ordering::Relaxed);
            assert!(pending + n <= self.output_limit);
        }
        result
    }

    pub(super) fn try_send(&self, buf: &[u8]) -> Result<usize, Error> {
        match self.try_bounded(buf) {
            Ok(0) => Err(Error::Closed),
            Ok(n) => Ok(n),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(0),
            Err(_) => Err(Error::Closed),
        }
    }
}

impl AsyncRead for Socket {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        ctx: &mut std::task::Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        std::pin::Pin::new(&mut self.stream).poll_read(ctx, buf)
    }
}

fn set_socket<T>(fd: RawFd, name: libc::c_int, value: &T) -> Result<(), Error> {
    // SAFETY: the borrowed fd is live and the option points to the documented C type.
    let status = unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            name,
            std::ptr::from_ref(value).cast(),
            std::mem::size_of::<T>() as libc::socklen_t,
        )
    };
    if status == 0 {
        Ok(())
    } else {
        Err(Error::Unavailable)
    }
}

#[cfg(target_os = "linux")]
fn pending(fd: RawFd) -> Result<usize, Error> {
    let mut n: libc::c_int = 0;
    // SAFETY: TIOCOUTQ writes one c_int for this connected TCP socket.
    let status = unsafe { libc::ioctl(fd, libc::TIOCOUTQ, &mut n) };
    if status != 0 || n < 0 {
        return Err(Error::Unavailable);
    }
    Ok(n as usize)
}

#[cfg(not(target_os = "linux"))]
fn pending(_: RawFd) -> Result<usize, Error> {
    Err(Error::Unavailable)
}

#[cfg(target_os = "linux")]
fn tcp_state(fd: RawFd) -> Result<u8, Error> {
    let mut info = std::mem::MaybeUninit::<libc::tcp_info>::zeroed();
    let mut size = std::mem::size_of::<libc::tcp_info>() as libc::socklen_t;
    // SAFETY: TCP_INFO writes at most size bytes to the aligned, zeroed struct.
    let status = unsafe {
        libc::getsockopt(
            fd,
            libc::IPPROTO_TCP,
            libc::TCP_INFO,
            info.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if status != 0 || size == 0 {
        return Err(Error::Unavailable);
    }
    // SAFETY: the allocation began initialized to zero and Linux wrote tcpi_state.
    Ok(unsafe { info.assume_init() }.tcpi_state)
}

#[cfg(not(target_os = "linux"))]
fn tcp_state(_: RawFd) -> Result<u8, Error> {
    Err(Error::Unavailable)
}

fn require_drain(state: u8, drain: Drain) -> Result<(), Error> {
    // A local client can close before its kernel acknowledges the TLS alert.
    // Once application output is drained, abort the lingering alert on peer FIN.
    if state == TCP_CLOSE || (state == TCP_CLOSE_WAIT && matches!(drain, Drain::CloseNotify)) {
        return Err(Error::Closed);
    }
    Ok(())
}

struct SocketWriter<'a>(&'a Socket);
impl Write for SocketWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.try_bounded(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
    fn write_vectored(&mut self, bufs: &[io::IoSlice<'_>]) -> io::Result<usize> {
        match bufs.iter().find(|b| !b.is_empty()) {
            Some(buf) => self.write(buf),
            None => Ok(0),
        }
    }
}

pub(super) struct Client {
    pub(super) socket: Socket,
    tls: ServerConnection,
    encrypted: [u8; CHUNK_BYTES],
    unread: Range<usize>,
    plaintext: usize,
    peer_closed: bool,
}

impl Client {
    fn new(socket: Socket, tls: ServerConnection) -> Self {
        Self {
            socket,
            tls,
            encrypted: [0; CHUNK_BYTES],
            unread: 0..0,
            plaintext: 0,
            peer_closed: false,
        }
    }

    pub(super) async fn handshake(
        socket: TcpStream,
        tls: Arc<ServerConfig>,
    ) -> Result<Self, Error> {
        let mut tls = ServerConnection::new(tls).map_err(|_| Error::Unavailable)?;
        tls.set_buffer_limit(Some(TLS_BYTES));
        let mut client = Self::new(Socket::new(socket)?, tls);
        while client.tls.is_handshaking() {
            client.flush().await?;
            if !client.poll_record().await? {
                return Err(Error::Closed);
            }
        }
        client.flush().await?;
        Ok(client)
    }

    pub(super) fn server_name(&self) -> Option<&str> {
        self.tls.server_name()
    }
    pub(super) fn has_buffered_plaintext(&mut self) -> Result<bool, Error> {
        while self.plaintext == 0 && !self.unread.is_empty() && !self.peer_closed {
            if !self.process_ciphertext()? {
                break;
            }
        }
        Ok(self.plaintext != 0)
    }
    pub(super) fn wants_write(&self) -> bool {
        self.tls.wants_write()
    }

    pub(super) async fn receive(&mut self, buf: &mut [u8]) -> Result<usize, Error> {
        if !self.fill_plaintext().await? {
            return Ok(0);
        }
        let n = self.tls.reader().read(buf).map_err(|_| Error::Closed)?;
        self.plaintext -= n;
        Ok(n)
    }

    pub(super) async fn upload_chunk(&mut self) -> Result<&[u8], Error> {
        if !self.fill_plaintext().await? {
            return Ok(&[]);
        }
        self.upload_plaintext()
    }

    pub(super) fn try_upload_chunk(&mut self, until: Instant) -> Result<Option<&[u8]>, Error> {
        while self.plaintext == 0
            && !self.peer_closed
            && Instant::now() < until
            && self.try_receive_upload_record()?
        {}
        if self.plaintext == 0 {
            return Ok(None);
        }
        self.upload_plaintext().map(Some)
    }

    fn upload_plaintext(&mut self) -> Result<&[u8], Error> {
        self.tls
            .reader()
            .into_first_chunk()
            .map_err(|_| Error::Closed)
    }

    fn try_receive_upload_record(&mut self) -> Result<bool, Error> {
        if self.unread.is_empty() {
            match self.socket.stream.try_read(&mut self.encrypted) {
                Ok(0) => return Err(Error::Integrity),
                Ok(count) => self.unread = 0..count,
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => return Ok(false),
                Err(_) => return Err(Error::Closed),
            }
        }
        let processed = self.process_ciphertext()?;
        self.check_read_traffic()?;
        Ok(processed)
    }

    pub(super) fn consume_upload(&mut self, bytes: usize) {
        self.tls.reader().consume(bytes);
        self.plaintext -= bytes;
    }

    async fn fill_plaintext(&mut self) -> Result<bool, Error> {
        while self.plaintext == 0 && self.receive_record().await? {}
        Ok(self.plaintext != 0)
    }

    async fn receive_record(&mut self) -> Result<bool, Error> {
        if self.peer_closed || !self.poll_record().await? {
            return Ok(false);
        }
        self.check_read_traffic()?;
        Ok(true)
    }

    fn check_read_traffic(&self) -> Result<(), Error> {
        // This profile emits no unsolicited post-handshake traffic. Never flush it on read.
        if self.wants_write() {
            return Err(Error::BadRequest);
        }
        Ok(())
    }

    async fn poll_record(&mut self) -> Result<bool, Error> {
        if self.unread.is_empty() {
            let count = self
                .socket
                .read(&mut self.encrypted)
                .await
                .map_err(|_| Error::Closed)?;
            self.unread = 0..count;
        }
        if self.unread.is_empty() {
            return Ok(false);
        }
        self.process_ciphertext()
    }

    fn process_ciphertext(&mut self) -> Result<bool, Error> {
        // Rustls can take only part of a socket read. Drain its plaintext
        // before feeding the unread ciphertext back into the deframer.
        let count = self
            .tls
            .read_tls(&mut &self.encrypted[self.unread.clone()])
            .map_err(|_| Error::Closed)?;
        if count == 0 {
            return Ok(false);
        }
        self.unread.start += count;
        let ready = self
            .tls
            .process_new_packets()
            .map_err(|_| Error::BadRequest)?;
        self.plaintext = ready.plaintext_bytes_to_read();
        if self.plaintext > 20 * 1024 {
            return Err(Error::BadRequest);
        }
        self.peer_closed = ready.peer_has_closed();
        Ok(true)
    }

    pub(super) fn queue(&mut self, data: &[u8]) -> Result<(), Error> {
        if self.wants_write() || data.len() > CHUNK_BYTES {
            return Err(Error::Unavailable);
        }
        let n = self.tls.writer().write(data).map_err(|_| Error::Closed)?;
        if n != data.len() {
            return Err(Error::Closed);
        }
        Ok(())
    }

    pub(super) fn try_flush(&mut self) -> Result<(), Error> {
        match self.tls.write_tls(&mut SocketWriter(&self.socket)) {
            Ok(0) => Err(Error::Closed),
            Ok(_) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(()),
            Err(_) => Err(Error::Closed),
        }
    }

    async fn flush(&mut self) -> Result<(), Error> {
        while self.wants_write() {
            self.socket.wait_output().await?;
            self.try_flush()?;
        }
        Ok(())
    }

    pub(super) fn close_notify(&mut self) {
        self.tls.send_close_notify();
    }
    pub(super) fn clean_close(&mut self) {
        let _ = self.socket.linger(false);
    }

    pub(super) async fn refuse(&mut self, response: &[u8]) -> Result<(), Error> {
        self.queue(response)?;
        self.close_notify();
        self.flush().await?;
        self.socket.wait_drained(Drain::Application).await?;
        self.clean_close();
        Ok(())
    }
}
