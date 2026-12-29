use axum::{
    body::{Body, Bytes},
    http::{HeaderMap, HeaderValue, header},
    response::Response,
};
use futures_util::future::{FutureExt, Shared};
use std::{
    convert::Infallible,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};

type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;
use tokio::{
    sync::{OwnedSemaphorePermit, oneshot, watch},
    time::{Instant, timeout, timeout_at},
};

pub const HEARTBEAT: Duration = Duration::from_secs(15);
pub const NATIVE_SEND_BYTES: usize = 96 * 1024;
pub const STREAM_CONNECTIONS: usize = 64;
pub const MEDIA_WATCH_CONNECTIONS: usize = 32;
pub const MEDIA_WATCH_OUTPUT_BYTES: usize = 4 * 1024;

pub enum ResumeError {
    Multiple,
    Invalid,
}

pub fn resume<'a>(
    headers: &'a HeaderMap,
    bootstrap: Option<&'a str>,
) -> Result<Option<&'a str>, ResumeError> {
    let mut reconnect = headers.get_all("last-event-id").iter();
    match (bootstrap, reconnect.next(), reconnect.next()) {
        (Some(_), Some(_), _) | (_, _, Some(_)) => Err(ResumeError::Multiple),
        (token, None, None) => Ok(token),
        (None, Some(value), None) => value.to_str().map(Some).map_err(|_| ResumeError::Invalid),
    }
}

pub const SEND_BUDGET: Duration = Duration::from_secs(5);

#[derive(Clone)]
pub struct StreamAuthority {
    check: Arc<dyn Fn() -> BoxFuture<bool> + Send + Sync>,
    interrupt: Option<Shared<BoxFuture<()>>>,
    fresh_verified: Arc<Mutex<Option<Instant>>>,
    on_written: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl StreamAuthority {
    pub fn new<F, Check>(check: F) -> Self
    where
        F: Fn() -> Check + Send + Sync + 'static,
        Check: Future<Output = bool> + Send + 'static,
    {
        Self {
            check: Arc::new(move || Box::pin(check())),
            interrupt: None,
            fresh_verified: Arc::new(Mutex::new(None)),
            on_written: None,
        }
    }

    pub fn check(&self) -> BoxFuture<bool> {
        (self.check)()
    }
    pub fn interrupt(&self) -> Option<BoxFuture<()>> {
        self.interrupt.clone().map(|s| Box::pin(s) as BoxFuture<()>)
    }
    pub fn with_browser_wake(mut self, wake: BrowserWake) -> Self {
        let check = self.clone();
        self.interrupt = Some(
            (Box::pin(async move {
                let mut wakes = wake.receiver;
                let _ =
                    timeout_at(wake.deadline, monitor(&mut wakes, wake.generation, &check)).await;
            }) as BoxFuture<()>)
                .shared(),
        );
        self
    }
    pub fn with_write_complete(mut self, hook: impl Fn() + Send + Sync + 'static) -> Self {
        self.on_written = Some(Arc::new(hook));
        self
    }
    pub fn note_written(&self) {
        if let Some(hook) = &self.on_written {
            hook();
        }
    }
    pub fn set_fresh_verification(&self, fresh: bool) {
        if let Ok(mut v) = self.fresh_verified.lock() {
            *v = fresh.then(Instant::now);
        }
    }
    pub fn consume_fresh_verification(&self, window: Duration) -> bool {
        self.fresh_verified
            .lock()
            .ok()
            .and_then(|mut v| v.take())
            .is_some_and(|at| at.elapsed() < window)
    }
}

pub fn unfold_body<S, Next, Step>(state: S, next: Next) -> Body
where
    S: Send + 'static,
    Next: Fn(S) -> Step + Send + 'static,
    Step: Future<Output = Option<(Bytes, S)>> + Send + 'static,
{
    Body::from_stream(futures_util::stream::unfold(
        (state, next),
        |(state, next)| async move {
            next(state)
                .await
                .map(|(bytes, state)| (Ok::<_, Infallible>(bytes), (state, next)))
        },
    ))
}

pub fn sse_response<S, Next, Step>(state: S, next: Next, authority: StreamAuthority) -> Response
where
    S: Send + 'static,
    Next: Fn(S) -> Step + Send + 'static,
    Step: Future<Output = Option<(Bytes, S)>> + Send + 'static,
{
    let body = unfold_body(
        (state, next, authority.interrupt()),
        |(state, next, mut interrupt)| async move {
            let (bytes, state) = next_or_interrupt(next(state), interrupt.as_mut()).await?;
            Some((bytes, (state, next, interrupt)))
        },
    );
    let mut response = Response::new(body);
    response.extensions_mut().insert(authority);
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    set_sse_transport_headers(response.headers_mut());
    response
}

pub fn set_sse_transport_headers(headers: &mut HeaderMap) {
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-store, no-transform"),
    );
    headers.insert(
        header::CONTENT_ENCODING,
        HeaderValue::from_static("identity"),
    );
    headers.insert("x-accel-buffering", HeaderValue::from_static("no"));
}

async fn next_or_interrupt<T>(
    next: impl Future<Output = Option<T>>,
    interrupt: Option<&mut BoxFuture<()>>,
) -> Option<T> {
    use futures_util::future::{Either, select};
    let Some(interrupt) = interrupt else {
        return next.await;
    };
    match select(interrupt, std::pin::pin!(next)).await {
        Either::Left(_) => None,
        Either::Right((frame, _)) => frame,
    }
}

pub struct BrowserWake {
    pub receiver: watch::Receiver<Option<u64>>,
    pub generation: u64,
    pub deadline: Instant,
}

pub const BROWSER_CONNECTIONS: usize = 16;
const FRAME_BYTES: usize = 8 * 1024;
const OUTPUT_BYTES: usize = 256 * 1024;
pub const BROWSER_LIFETIME: std::time::Duration = std::time::Duration::from_secs(60);

pub struct BrowserStream {
    _permit: OwnedSemaphorePermit,
    remaining: usize,
    pending: Option<oneshot::Receiver<()>>,
}

impl BrowserStream {
    pub fn new(permit: OwnedSemaphorePermit) -> Self {
        Self {
            _permit: permit,
            remaining: OUTPUT_BYTES,
            pending: None,
        }
    }

    pub fn first_frame(pending: &[u8]) -> Option<usize> {
        pending[..pending.len().min(FRAME_BYTES)]
            .windows(2)
            .position(|pair| pair == b"\n\n")
            .map(|end| end + 2)
    }

    pub async fn wait_for_send(&mut self) -> Option<()> {
        if let Some(receipt) = self.pending.take() {
            let _ = timeout(SEND_BUDGET, receipt).await.ok()?;
        }
        (self.remaining != 0).then_some(())
    }

    pub fn account(&mut self, bytes: Bytes) -> Option<Bytes> {
        if bytes.len() > FRAME_BYTES {
            return None;
        }
        self.remaining = self.remaining.checked_sub(bytes.len())?;
        let (sent, receipt) = oneshot::channel();
        self.pending = Some(receipt);
        Some(Bytes::from_owner(PendingFrame { bytes, _sent: sent }))
    }
}

struct PendingFrame {
    bytes: Bytes,
    _sent: oneshot::Sender<()>,
}

impl AsRef<[u8]> for PendingFrame {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

pub async fn wait_for_shutdown(shutdown: &mut watch::Receiver<bool>) {
    while !*shutdown.borrow_and_update() {
        if shutdown.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

async fn monitor(wakes: &mut watch::Receiver<Option<u64>>, expected: u64, check: &StreamAuthority) {
    loop {
        if *wakes.borrow_and_update() != Some(expected)
            || !matches!(timeout(SEND_BUDGET, check.check()).await, Ok(true))
            || wakes.changed().await.is_err()
        {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn interruption(
        mut wakes: watch::Receiver<Option<u64>>,
        expected: u64,
        check: StreamAuthority,
        deadline: Instant,
    ) -> BoxFuture<()> {
        Box::pin(async move {
            let _ = timeout_at(deadline, monitor(&mut wakes, expected, &check)).await;
        })
    }

    #[test]
    fn browser_frames_and_total_output_are_bounded() {
        let permit = std::sync::Arc::new(tokio::sync::Semaphore::new(1))
            .try_acquire_owned()
            .unwrap();
        let mut stream = BrowserStream::new(permit);
        let mut frame = vec![b'a'; FRAME_BYTES];
        frame[FRAME_BYTES - 2..].copy_from_slice(b"\n\n");
        assert_eq!(BrowserStream::first_frame(&frame), Some(FRAME_BYTES));
        frame.insert(0, b'a');
        assert_eq!(BrowserStream::first_frame(&frame), None);
        assert!(stream.account(Bytes::from(frame)).is_none());
        for _ in 0..(OUTPUT_BYTES / FRAME_BYTES) {
            assert!(
                stream
                    .account(Bytes::from(vec![b'a'; FRAME_BYTES]))
                    .is_some()
            );
        }
        assert!(
            stream
                .account(Bytes::from_static(b": heartbeat\n\n"))
                .is_none()
        );
    }

    fn allow() -> std::future::Ready<bool> {
        std::future::ready(true)
    }

    fn probe(alive: Arc<std::sync::atomic::AtomicBool>) -> impl Fn() -> std::future::Ready<bool> {
        move || std::future::ready(alive.load(std::sync::atomic::Ordering::Acquire))
    }

    #[tokio::test(start_paused = true)]
    async fn browser_deadline_applies_to_a_quiet_stream() {
        let (_notify, wakes) = watch::channel(Some(1));
        let now = Instant::now();
        interruption(
            wakes,
            1,
            StreamAuthority::new(allow),
            now + BROWSER_LIFETIME,
        )
        .await;
        assert_eq!(now.elapsed(), BROWSER_LIFETIME);
    }

    #[tokio::test]
    async fn browser_wake_rechecks_authority_and_closes() {
        let (notify, wakes) = watch::channel(Some(1));
        let alive = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let check = StreamAuthority::new(probe(alive.clone()));
        let deadline = Instant::now() + BROWSER_LIFETIME;
        let monitor = tokio::spawn(interruption(wakes, 1, check, deadline));
        tokio::task::yield_now().await;
        assert!(!monitor.is_finished());
        alive.store(false, std::sync::atomic::Ordering::Release);
        notify.send_modify(|_| ());
        timeout(SEND_BUDGET, monitor).await.unwrap().unwrap();
    }

    fn counted_probe(
        alive: Arc<std::sync::atomic::AtomicBool>,
        checks: Arc<std::sync::atomic::AtomicUsize>,
    ) -> StreamAuthority {
        use std::sync::atomic::Ordering;
        StreamAuthority::new(move || {
            checks.fetch_add(1, Ordering::SeqCst);
            std::future::ready(alive.load(Ordering::Acquire))
        })
    }

    async fn run_shutdown_waiter(mut rx: watch::Receiver<bool>) {
        wait_for_shutdown(&mut rx).await;
    }

    #[tokio::test]
    async fn browser_interrupt_shares_one_monitor_across_stream_and_listener() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let (notify, wakes) = watch::channel(Some(1));
        let alive = Arc::new(AtomicBool::new(true));
        let checks = Arc::new(AtomicUsize::new(0));
        let auth = counted_probe(alive.clone(), checks.clone()).with_browser_wake(BrowserWake {
            receiver: wakes,
            generation: 1,
            deadline: Instant::now() + BROWSER_LIFETIME,
        });
        let first = tokio::spawn(auth.interrupt().unwrap());
        let second = tokio::spawn(auth.interrupt().unwrap());
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(checks.load(Ordering::SeqCst), 1);
        assert!(!first.is_finished() && !second.is_finished());
        alive.store(false, Ordering::Release);
        notify.send_modify(|_| ());
        timeout(SEND_BUDGET, first).await.unwrap().unwrap();
        timeout(SEND_BUDGET, second).await.unwrap().unwrap();
        assert_eq!(checks.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn wait_for_shutdown_resolves_only_on_true() {
        let (tx_drop, mut dropped) = watch::channel(false);
        drop(tx_drop);
        assert!(
            timeout(Duration::from_millis(25), wait_for_shutdown(&mut dropped))
                .await
                .is_err()
        );
        let (tx, rx) = watch::channel(false);
        let task = tokio::spawn(run_shutdown_waiter(rx));
        let _ = tx.send(false);
        tokio::time::sleep(Duration::from_millis(15)).await;
        assert!(!task.is_finished());
        let _ = tx.send(true);
        timeout(Duration::from_millis(200), task)
            .await
            .unwrap()
            .unwrap();
    }

    #[test]
    fn fresh_verification_is_one_shot_and_cleared_on_invalidation() {
        let auth = StreamAuthority::new(allow);
        assert!(!auth.consume_fresh_verification(Duration::from_secs(1)));
        auth.set_fresh_verification(true);
        assert!(auth.consume_fresh_verification(Duration::from_secs(1)));
        assert!(!auth.consume_fresh_verification(Duration::from_secs(1)));
        auth.set_fresh_verification(true);
        auth.set_fresh_verification(false);
        assert!(!auth.consume_fresh_verification(Duration::from_secs(1)));
    }
}
