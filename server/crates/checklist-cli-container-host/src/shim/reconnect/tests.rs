use super::*;
use crate::{Refusal, passing::receive_stdio, shim::answer};
use std::{
    io::{PipeReader, PipeWriter},
    os::{
        fd::AsFd,
        unix::{fs::MetadataExt, net::UnixListener},
    },
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
    thread::JoinHandle,
};

const FAST: Backoff = Backoff {
    first: Duration::from_millis(10),
    most: Duration::from_millis(40),
    total: Duration::from_millis(300),
    stable: Duration::from_secs(30),
    spread: Duration::ZERO,
};

/// What the fake host does on one connection.
enum Step {
    /// Take the stdio and close without a reply, as a stopped host does.
    Vanish,
    /// Refuse at once without reading the stdio, as the accept loop does when busy.
    Busy,
    /// Take the stdio and reply.
    Reply(Result<(), Refusal>),
}

/// A socket path of its own for each test.
fn socket() -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let next = NEXT.fetch_add(1, Ordering::Relaxed);
    let name = format!("cl-reconnect-{}-{next}.sock", std::process::id());
    let path = std::env::temp_dir().join(name);
    let _ = std::fs::remove_file(&path);
    path
}

fn identity(fd: BorrowedFd<'_>) -> (u64, u64) {
    let file = std::fs::File::from(fd.try_clone_to_owned().unwrap());
    let meta = file.metadata().unwrap();
    (meta.dev(), meta.ino())
}

type ReceivedStdio = ([(u64, u64); 2], bool);

/// Serve `steps` on one connection each and return the stdio identities received.
/// A shim that stops early leaves the host waiting at most 10 s for a connection.
fn host(listener: UnixListener, steps: Vec<Step>) -> JoinHandle<Vec<ReceivedStdio>> {
    listener.set_nonblocking(true).unwrap();
    thread::spawn(move || {
        steps
            .into_iter()
            .map_while(|step| Some(serve(&accept(&listener)?, step)))
            .flatten()
            .collect()
    })
}

fn accept(listener: &UnixListener) -> Option<UnixStream> {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Ok((stream, _)) = listener.accept() {
            stream.set_nonblocking(false).unwrap();
            return Some(stream);
        }
        thread::sleep(Duration::from_millis(5));
    }
    None
}

fn serve(stream: &UnixStream, step: Step) -> Option<([(u64, u64); 2], bool)> {
    let outcome = match step {
        Step::Busy => {
            stream.set_nonblocking(true).unwrap();
            answer(stream, Err(Refusal::Busy)).unwrap();
            return None;
        }
        Step::Vanish => None,
        Step::Reply(outcome) => Some(outcome),
    };
    let (requests, replies, reconnected) = receive_stdio(stream).unwrap();
    if let Some(outcome) = outcome {
        answer(stream, outcome).unwrap();
    }
    Some((
        [identity(requests.fd.as_fd()), identity(replies.fd.as_fd())],
        reconnected,
    ))
}

struct Provider {
    stdin: PipeReader,
    stdout: PipeWriter,
    _ends: (PipeWriter, PipeReader),
}

impl Provider {
    fn new() -> Self {
        let (stdin, input) = std::io::pipe().unwrap();
        let (output, stdout) = std::io::pipe().unwrap();
        Self {
            stdin,
            stdout,
            _ends: (input, output),
        }
    }

    fn stdio(&self) -> Stdio<'_> {
        (self.stdin.as_fd(), self.stdout.as_fd())
    }

    fn identities(&self) -> [(u64, u64); 2] {
        [identity(self.stdin.as_fd()), identity(self.stdout.as_fd())]
    }
}

/// Run the shim against a fake host that follows `steps`.
fn shim(steps: Vec<Step>, provider: &dyn Fn() -> bool) -> (io::Result<Reply>, usize, bool) {
    let (reply, received, same) = shim_flags(steps, provider);
    (reply, received.len(), same)
}

fn shim_flags(
    steps: Vec<Step>,
    provider: &dyn Fn() -> bool,
) -> (io::Result<Reply>, Vec<bool>, bool) {
    let path = socket();
    let listener = UnixListener::bind(&path).unwrap();
    let host = host(listener, steps);
    let pipes = Provider::new();
    let reply = run(&path, pipes.stdio(), &FAST, provider);
    let _ = std::fs::remove_file(&path);
    let received = host.join().unwrap();
    let same = received.iter().all(|(ends, _)| *ends == pipes.identities());
    let flags = received.into_iter().map(|(_, flag)| flag).collect();
    (reply, flags, same)
}

#[test]
fn a_lost_host_gets_the_same_stdio_again() {
    let steps = vec![Step::Vanish, Step::Vanish, Step::Reply(Ok(()))];
    let (reply, flags, same) = shim_flags(steps, &|| true);
    assert_eq!(reply.unwrap(), Reply::Admitted);
    assert_eq!(flags, [false, true, true]);
    assert!(same, "the host received other descriptors");
}

#[test]
fn a_refusal_on_reconnect_ends_the_shim() {
    let steps = vec![Step::Vanish, Step::Reply(Err(Refusal::UnknownProcess))];
    let (reply, connections, same) = shim(steps, &|| true);
    assert_eq!(reply.unwrap(), Reply::Refused("UNKNOWN_PROCESS".into()));
    assert_eq!(connections, 2);
    assert!(same);
}

/// After a restart many shims connect at once; the busy refusal is a reason to wait.
#[test]
fn a_busy_host_during_a_reconnect_gets_another_attempt() {
    let steps = vec![Step::Vanish, Step::Busy, Step::Reply(Ok(()))];
    let (reply, connections, same) = shim(steps, &|| true);
    assert_eq!(reply.unwrap(), Reply::Admitted);
    assert_eq!(connections, 2);
    assert!(same);
}

#[test]
fn a_busy_host_on_the_first_connection_ends_the_shim() {
    assert!(!again(&Ok(Reply::Refused(BUSY.into())), false));
    assert!(again(&Ok(Reply::Refused(BUSY.into())), true));
    assert!(!again(&Ok(Reply::Refused("EXTRA_HOLDER".into())), true));
    let malformed = io::Error::new(io::ErrorKind::InvalidData, "malformed host reply");
    assert!(!again(&Err(malformed), true));
    let reset = io::Error::from(io::ErrorKind::ConnectionReset);
    assert!(
        again(&Err(reset), false),
        "a reset with no reply line is a loss"
    );
}

#[test]
fn a_host_that_does_not_come_back_ends_the_shim_after_the_window() {
    let start = Instant::now();
    let (reply, connections, _) = shim(vec![Step::Vanish], &|| true);
    let error = reply.unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut, "{error}");
    assert_eq!(connections, 1);
    let took = start.elapsed();
    assert!(took >= FAST.total && took < FAST.total * 3, "{took:?}");
}

#[test]
fn a_provider_that_ended_stops_the_reconnect() {
    let (reply, connections, _) = shim(vec![Step::Vanish], &|| false);
    assert!(reply.unwrap_err().to_string().contains("provider ended"));
    assert_eq!(connections, 1);
}

#[test]
fn the_waits_double_to_the_longest_and_stop_at_the_deadline() {
    let mut window = Window::new(&FAST);
    let waits: Vec<_> = (0..4).map(|_| window.next_wait().unwrap()).collect();
    let ms = Duration::from_millis;
    assert_eq!(waits, [ms(10), ms(20), ms(40), ms(40)]);
    window.deadline = Instant::now();
    assert_eq!(window.next_wait(), None);
    let spread = Backoff {
        spread: Duration::from_secs(1),
        total: Duration::from_secs(10),
        ..FAST
    };
    let offset = u64::from(std::process::id()) % 1000;
    let first = Window::new(&spread).next_wait().unwrap();
    assert_eq!(first, FAST.first + Duration::from_millis(offset));
}
