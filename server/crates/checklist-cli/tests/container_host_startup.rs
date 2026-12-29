#![cfg(target_os = "linux")]

use serde_json::json;
use std::{
    fs,
    io::Read,
    os::unix::{fs::FileTypeExt, net::UnixStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, Instant},
};

const STARTUP_TIMEOUT: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_millis(20);
const SHIM_PATH: &str = "/bin/true";

static NEXT_DIR_ID: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let id = NEXT_DIR_ID.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("{prefix}-{}-{id}", std::process::id()));
        fs::create_dir_all(&dir).expect("create temp test directory");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct ChildGuard(Option<Child>);

impl ChildGuard {
    fn new(child: Child) -> Self {
        Self(Some(child))
    }

    fn child_mut(&mut self) -> &mut Child {
        self.0.as_mut().expect("child still owned")
    }

    fn stop_and_read_stderr(mut self) -> String {
        let mut child = self.0.take().expect("child still owned");
        let _ = child.kill();
        let _ = child.wait();
        read_stderr(&mut child)
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn sha256_hex(path: &Path) -> String {
    let bytes = fs::read(path).expect("read shim fixture");
    let digest = ring::digest::digest(&ring::digest::SHA256, &bytes);
    digest
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn write_minimal_config(dir: &Path) -> (PathBuf, [PathBuf; 3]) {
    let main_socket = dir.join("checklist-host.sock");
    let ro_socket = dir.join("checklist-host-ro.sock");
    let int_socket = dir.join("checklist-host-integration.sock");
    let config_path = dir.join("config.json");
    let config = json!({
        "socket": main_socket,
        "shim_path": SHIM_PATH,
        "shim_sha256": sha256_hex(Path::new(SHIM_PATH)),
        "uid": 1000,
        "gid": 1000,
        "providers": [{"path": SHIM_PATH, "kind": "claude"}],
        "issuers": [{
            "name": "test-issuer",
            "container": "test-container",
            "provider": "claude",
            "workspaces": []
        }]
    });
    fs::write(
        &config_path,
        serde_json::to_vec(&config).expect("serialize config"),
    )
    .expect("write minimal config");
    (config_path, [main_socket, ro_socket, int_socket])
}

fn is_socket(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_socket())
}

fn read_stderr(child: &mut Child) -> String {
    let mut stderr = String::new();
    if let Some(mut pipe) = child.stderr.take() {
        let _ = pipe.read_to_string(&mut stderr);
    }
    stderr
}

fn wait_for_sockets(child: &mut Child, sockets: &[PathBuf; 3]) -> Result<(), String> {
    let deadline = Instant::now() + STARTUP_TIMEOUT;
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait().expect("poll container-host child") {
            let stderr = read_stderr(child);
            return Err(format!(
                "container-host exited early with {status}:\n{stderr}"
            ));
        }
        if sockets.iter().all(|path| is_socket(path)) {
            return Ok(());
        }
        thread::sleep(POLL_INTERVAL);
    }
    let _ = child.kill();
    let _ = child.wait();
    let stderr = read_stderr(child);
    Err(format!(
        "timed out waiting for container-host sockets:\n{stderr}"
    ))
}

#[test]
fn container_host_starts_and_binds_sockets_without_nested_runtime_panic() {
    let dir = TempDir::new("cl-ch-start");
    let (config_path, sockets) = write_minimal_config(dir.path());
    let child = Command::new(env!("CARGO_BIN_EXE_checklist"))
        .args(["container-host", "--config"])
        .arg(&config_path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn checklist container-host");
    let mut guard = ChildGuard::new(child);

    if let Err(failure) = wait_for_sockets(guard.child_mut(), &sockets) {
        panic!("{failure}");
    }

    let _stream = UnixStream::connect(&sockets[0]).expect("connect to bound main socket");
    assert!(
        guard
            .child_mut()
            .try_wait()
            .expect("poll running container-host")
            .is_none(),
        "container-host should stay running after binding sockets"
    );

    let stderr = guard.stop_and_read_stderr();
    assert!(
        !stderr.contains("Cannot start a runtime from within a runtime"),
        "unexpected nested runtime panic:\n{stderr}"
    );
    assert!(
        !stderr.contains("panicked"),
        "unexpected panic during container-host startup:\n{stderr}"
    );
}

#[test]
fn container_host_validates_origin_and_native_dispatch_keeps_precedence() {
    let dir = TempDir::new("cl-ch-cli");
    let (config_path, _) = write_minimal_config(dir.path());

    let bad_origin = Command::new(env!("CARGO_BIN_EXE_checklist"))
        .args([
            "--server",
            "http://insecure.example",
            "container-host",
            "--config",
        ])
        .arg(&config_path)
        .output()
        .expect("run container-host with invalid origin");
    assert!(!bad_origin.status.success());
    let bad_origin_stderr = String::from_utf8_lossy(&bad_origin.stderr);
    assert!(
        bad_origin_stderr.contains("Checklist requires a canonical HTTPS server origin."),
        "unexpected stderr: {bad_origin_stderr}"
    );
    assert!(!bad_origin_stderr.contains("panicked"));

    let native = Command::new(env!("CARGO_BIN_EXE_checklist"))
        .args(["provider-host", "unexpected-arg"])
        .output()
        .expect("run native provider-host dispatch");
    assert!(!native.status.success());
    let native_stderr = String::from_utf8_lossy(&native.stderr);
    assert!(
        native_stderr.contains("Checklist provider binding could not be verified."),
        "native dispatch should run before clap parsing; got: {native_stderr}"
    );
    assert!(!native_stderr.contains("unrecognized subcommand"));

    let missing_config = Command::new(env!("CARGO_BIN_EXE_checklist"))
        .args(["container-host", "--config"])
        .arg(dir.path().join("does-not-exist.json"))
        .output()
        .expect("run container-host with missing config");
    assert!(!missing_config.status.success());
    let missing_stderr = String::from_utf8_lossy(&missing_config.stderr);
    assert!(
        missing_stderr.contains("Checklist: "),
        "unexpected missing-config stderr: {missing_stderr}"
    );
    assert!(!missing_stderr.contains("panicked"));

    let version = Command::new(env!("CARGO_BIN_EXE_checklist"))
        .arg("--version")
        .output()
        .expect("run checklist --version");
    assert!(version.status.success());
    assert!(String::from_utf8_lossy(&version.stdout).contains("checklist-cli"));
}
