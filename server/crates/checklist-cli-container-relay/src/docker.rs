//! Docker facts: bounded `docker inspect` with deadline, line parser and cgroup container ID.
use std::io::{self, Read};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const INSPECT_LIMIT: Duration = Duration::from_secs(5);
const INSPECT_MAX_BYTES: usize = 4 * 1024 * 1024;
const STDERR_MAX_BYTES: usize = 64 * 1024;
type PipeMsg = (bool, io::Result<Vec<u8>>);

pub fn docker_inspect(format: &str, names: &[&str]) -> io::Result<Vec<u8>> {
    let mut cmd = Command::new("docker");
    cmd.args(["inspect", "--type", "container", "--format"]);
    cmd.arg(format).args(names);
    run_bounded(&mut cmd, INSPECT_LIMIT, INSPECT_MAX_BYTES, names.len() > 1)
}
fn run_bounded(cmd: &mut Command, lim: Duration, max: usize, partial: bool) -> io::Result<Vec<u8>> {
    cmd.stdin(Stdio::null());
    let mut child = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let deadline = Instant::now() + lim;
    let (tx, rx) = mpsc::channel();
    let out_h = spawn_reader(child.stdout.take(), max, tx.clone(), true);
    let err_h = spawn_reader(child.stderr.take(), STDERR_MAX_BYTES, tx, false);
    let collected = collect_pipes(&rx, deadline, max);
    if collected.is_err() {
        let (_k, _w) = (child.kill(), child.wait());
    }
    let (_a, _b) = (out_h.join(), err_h.join());
    let (stdout, stderr) = collected?;
    check_status(wait_status(&mut child, deadline)?, stdout, &stderr, partial)
}
fn spawn_reader<R: Read + Send + 'static>(
    pipe: Option<R>,
    limit: usize,
    tx: mpsc::Sender<PipeMsg>,
    is_out: bool,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let mut buf = Vec::new();
        let res = match pipe {
            Some(p) => p.take(limit as u64 + 1).read_to_end(&mut buf).map(|_| buf),
            None => Ok(buf),
        };
        let _ = tx.send((is_out, res));
    })
}
fn collect_pipes(
    rx: &mpsc::Receiver<PipeMsg>,
    deadline: Instant,
    max: usize,
) -> io::Result<(Vec<u8>, Vec<u8>)> {
    let (mut out, mut err) = (None, None);
    while out.is_none() || err.is_none() {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return Err(timed_out());
        }
        let (is_out, res) = match rx.recv_timeout(rem) {
            Ok(msg) => msg,
            Err(RecvTimeoutError::Timeout) => return Err(timed_out()),
            Err(RecvTimeoutError::Disconnected) => return Err(io::Error::other("reader ended")),
        };
        let bytes = res?;
        if is_out && bytes.len() > max {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "inspect output too large",
            ));
        }
        *(if is_out { &mut out } else { &mut err }) = Some(bytes);
    }
    Ok((out.unwrap_or_default(), err.unwrap_or_default()))
}
fn wait_status(child: &mut Child, deadline: Instant) -> io::Result<ExitStatus> {
    let mut wait = Duration::from_millis(1);
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            let (_k, _w) = (child.kill(), child.wait());
            return Err(timed_out());
        }
        thread::sleep(wait.min(rem));
        wait = (wait * 2).min(Duration::from_millis(50));
    }
}
fn check_status(st: ExitStatus, out: Vec<u8>, err: &[u8], partial: bool) -> io::Result<Vec<u8>> {
    let text = String::from_utf8_lossy(err);
    let mut lines = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .peekable();
    let miss = lines.peek().is_some()
        && lines.all(|l| l.contains("No such container") || l.contains("No such object"));
    if st.success() || (partial && st.code() == Some(1) && !out.is_empty() && miss) {
        return Ok(out);
    }
    let detail = text.trim();
    Err(io::Error::other(format!(
        "docker inspect failed ({st}): {detail}"
    )))
}
fn timed_out() -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        "docker inspect took longer than 5 s",
    )
}
pub fn parse_inspect(line: &str) -> Option<(String, String, i32)> {
    let mut f = line.split_whitespace();
    let name = f.next()?.strip_prefix('/')?;
    let id = f.next().filter(|id| is_container_id(id))?;
    let pid = f.next()?.parse().ok().filter(|p| *p > 0)?;
    (f.next() == Some("true") && f.next().is_none()).then(|| (name.to_owned(), id.to_owned(), pid))
}
pub fn docker_id(cgroup: &str) -> Option<&str> {
    let rest = cgroup.strip_prefix("/system.slice/docker-")?;
    rest.strip_suffix(".scope").filter(|id| is_container_id(id))
}
fn is_container_id(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}
#[cfg(test)]
mod tests;
