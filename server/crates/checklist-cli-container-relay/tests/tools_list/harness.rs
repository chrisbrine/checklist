use checklist_cli_container_relay::{
    ConversationTarget, Refusal, Tools,
    broker::{self, Enrollment, Host},
};
use checklist_client::commands::mcp::channel::{
    BeforeDispatch, BrokerIo, BrokerReply, Disposition, stamp_deadline,
};
use serde_json::{Value, json};
use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::{Cell, RefCell},
    collections::BTreeSet,
    io,
    pin::Pin,
    rc::Rc,
    sync::atomic::{AtomicUsize, Ordering},
    task::{Context, Poll, Waker},
    time::Duration,
};
use tokio::{
    io::{AsyncBufRead, AsyncRead, AsyncWrite, BufReader, ReadBuf},
    time::Instant as TokioInstant,
};
use uuid::Uuid;

pub(crate) const ORIGIN: &str = "https://checklist.example.test";

struct CountingAllocator;

#[derive(Clone, Copy, Default)]
pub(crate) struct AllocStats {
    pub(crate) alloc_count: usize,
    pub(crate) alloc_bytes: usize,
    pub(crate) live_bytes: usize,
    pub(crate) peak_live_bytes: usize,
}

static ACTIVE_MEASURERS: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static ALLOC_STATS: Cell<Option<AllocStats>> = const { Cell::new(None) };
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

// SAFETY: allocation and deallocation forward unchanged layouts to the system allocator.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: caller upholds non-zero layout requirements.
        let ptr = unsafe { System.alloc(layout) };
        if ptr.is_null() {
            return ptr;
        }
        record_alloc(|mut stats| {
            stats.alloc_count += 1;
            stats.alloc_bytes += layout.size();
            stats.live_bytes += layout.size();
            stats.peak_live_bytes = stats.peak_live_bytes.max(stats.live_bytes);
            stats
        });
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        record_alloc(|mut stats| {
            stats.live_bytes = stats.live_bytes.saturating_sub(layout.size());
            stats
        });
        // SAFETY: caller supplies the original pointer and layout from `alloc`.
        unsafe { System.dealloc(ptr, layout) };
    }
}

fn record_alloc(update: impl FnOnce(AllocStats) -> AllocStats) {
    if ACTIVE_MEASURERS.load(Ordering::Relaxed) == 0 {
        return;
    }
    let _ = ALLOC_STATS.try_with(|cell| {
        if let Some(stats) = cell.get() {
            cell.set(Some(update(stats)));
        }
    });
}

pub(crate) fn measure_allocs<T>(run: impl FnOnce() -> T) -> (T, AllocStats) {
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            ALLOC_STATS.set(None);
            ACTIVE_MEASURERS.fetch_sub(1, Ordering::Relaxed);
        }
    }
    ACTIVE_MEASURERS.fetch_add(1, Ordering::Relaxed);
    ALLOC_STATS.set(Some(AllocStats::default()));
    let _guard = Guard;
    let value = run();
    let stats = ALLOC_STATS.replace(None).unwrap_or_default();
    (value, stats)
}

#[derive(Default)]
pub(crate) struct StubHost {
    pub(crate) discovery_current: bool,
    pub(crate) git: bool,
    pub(crate) read_only: bool,
    pub(crate) stored: Tools,
    pub(crate) enroll_tools: Vec<Tools>,
    pub(crate) enroll_index: usize,
}

impl Host for StubHost {
    type Session = ();

    async fn conversation(&self, request: &Value) -> Result<ConversationTarget, Refusal> {
        let id = request["params"]["_meta"]["conversation"]
            .as_str()
            .and_then(|s| Uuid::parse_str(s).ok())
            .ok_or(Refusal::NoSessionId)?;
        Ok(ConversationTarget::root(id))
    }

    async fn recheck(&self) -> Result<(), Refusal> {
        Ok(())
    }

    fn close(&self) {}

    fn discovery_current(&self) -> bool {
        self.discovery_current
    }

    fn stored_catalog(&self) -> Tools {
        self.stored.clone()
    }

    fn git_capture_available(&self) -> bool {
        self.git
    }

    fn read_only(&self) -> bool {
        self.read_only
    }

    fn held_conversations(&self, _deadline: TokioInstant) -> Option<BTreeSet<Uuid>> {
        None
    }

    fn can_release_checkout(&self, _session: &mut ()) -> bool {
        true
    }

    async fn enroll(
        &mut self,
        _conversation: &ConversationTarget,
        _io: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
        _window: (&Value, TokioInstant),
    ) -> io::Result<Enrollment<()>> {
        let idx = self
            .enroll_index
            .min(self.enroll_tools.len().saturating_sub(1));
        self.enroll_index += 1;
        let tools = self.enroll_tools.get(idx).cloned().unwrap_or_default();
        Ok(BeforeDispatch::Finished(Ok(((), tools))))
    }

    async fn exchange(
        &mut self,
        _session: &mut (),
        _io: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
        request: Value,
        _deadline: TokioInstant,
    ) -> io::Result<Option<BrokerReply>> {
        let reply = json!({
            "jsonrpc": "2.0",
            "id": request["id"],
            "result": {"structuredContent": {}}
        });
        Ok(Some((reply, Disposition::Continue)))
    }
}

/// In-order request/reply channel for driving `broker::serve`: each reply line ending in
/// `\n` unlocks the next pre-encoded request frame.
struct StepState<'a> {
    requests: &'a [Vec<u8>],
    index: usize,
    offset: usize,
    unlocked: usize,
    bytes_written: usize,
    capture_last: bool,
    current_line: Vec<u8>,
    last_line: Vec<u8>,
    reader_waker: Option<Waker>,
}

struct StepReader<'a>(Rc<RefCell<StepState<'a>>>);
struct StepWriter<'a>(Rc<RefCell<StepState<'a>>>);

fn step_channel(requests: &[Vec<u8>], capture_last: bool) -> (StepReader<'_>, StepWriter<'_>) {
    let state = Rc::new(RefCell::new(StepState {
        requests,
        index: 0,
        offset: 0,
        unlocked: 1,
        bytes_written: 0,
        capture_last,
        current_line: Vec::new(),
        last_line: Vec::new(),
        reader_waker: None,
    }));
    (StepReader(Rc::clone(&state)), StepWriter(state))
}

impl AsyncRead for StepReader<'_> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let mut state = self.0.borrow_mut();
        if state.index >= state.requests.len() {
            return Poll::Ready(Ok(()));
        }
        if state.index >= state.unlocked {
            state.reader_waker = Some(cx.waker().clone());
            return Poll::Pending;
        }
        let slice = &state.requests[state.index][state.offset..];
        let count = slice.len().min(buf.remaining());
        buf.put_slice(&slice[..count]);
        state.offset += count;
        if state.offset == state.requests[state.index].len() {
            state.index += 1;
            state.offset = 0;
        }
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for StepWriter<'_> {
    fn poll_write(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let mut state = self.0.borrow_mut();
        state.bytes_written += buf.len();
        let newlines = buf.iter().filter(|byte| **byte == b'\n').count();
        if state.capture_last {
            capture_lines(&mut state, buf);
        }
        if newlines > 0 {
            state.unlocked += newlines;
            let _ = state.reader_waker.take().map(Waker::wake);
        }
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

fn capture_lines(state: &mut StepState<'_>, buf: &[u8]) {
    for chunk in buf.split_inclusive(|byte| *byte == b'\n') {
        state.current_line.extend_from_slice(chunk);
        if chunk.ends_with(b"\n") {
            std::mem::swap(&mut state.last_line, &mut state.current_line);
            state.current_line.clear();
        }
    }
}

fn stamped_frame(id: &Value, method: &str, conversation: Option<Uuid>) -> Vec<u8> {
    let mut request = json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": {
            "name": "service_info",
            "arguments": {},
            "_meta": {"conversation": conversation.map(|c| c.to_string())}
        }
    });
    stamp_deadline(&mut request, TokioInstant::now() + Duration::from_secs(10)).unwrap();
    let mut bytes = serde_json::to_vec(&request).unwrap();
    bytes.push(b'\n');
    bytes
}

pub(crate) fn build_session_requests(enroll_count: usize, list_ids: &[Value]) -> Vec<Vec<u8>> {
    let mut origin = serde_json::to_vec(&json!({"origin": ORIGIN})).unwrap();
    origin.push(b'\n');
    let mut requests = Vec::with_capacity(1 + enroll_count + list_ids.len());
    requests.push(origin);
    for idx in 0..enroll_count {
        let conv = Uuid::from_u128((idx + 1) as u128);
        requests.push(stamped_frame(&json!(idx + 1), "tools/call", Some(conv)));
    }
    for id in list_ids {
        requests.push(stamped_frame(id, "tools/list", None));
    }
    requests
}

pub(crate) fn current_thread_rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap()
}

pub(crate) fn active_host(catalog: &Tools) -> StubHost {
    StubHost {
        discovery_current: true,
        git: true,
        enroll_tools: vec![catalog.clone()],
        ..StubHost::default()
    }
}

pub(crate) fn run_serve_capture_last_frame(host: &mut StubHost, requests: &[Vec<u8>]) -> Vec<u8> {
    let rt = current_thread_rt();
    let (reader, mut writer) = step_channel(requests, true);
    let mut reader = BufReader::new(reader);
    rt.block_on(broker::serve(host, ORIGIN, &mut reader, &mut writer))
        .unwrap();
    writer.0.borrow().last_line.clone()
}

pub(crate) fn run_serve_sink(
    rt: &tokio::runtime::Runtime,
    catalog: &Tools,
    requests: &[Vec<u8>],
) -> usize {
    let mut host = active_host(catalog);
    let (reader, mut writer) = step_channel(requests, false);
    let mut reader = BufReader::new(reader);
    rt.block_on(broker::serve(&mut host, ORIGIN, &mut reader, &mut writer))
        .unwrap();
    writer.0.borrow().bytes_written
}
