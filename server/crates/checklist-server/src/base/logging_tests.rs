use super::log_subscriber;
use axum::{
    http::{Method, StatusCode},
    response::IntoResponse,
};
use checklist_api_identity::browser::{Observation, reject};
use checklist_store_core::{AuthError, Error};
use serde_json::Value;
use std::sync::{Arc, Mutex};
// The `log` crate as SQLx uses it: SQLx enables tracing's `log` feature, and
// tracing's own macros expand to `tracing::log`.
use tracing::log;
use tracing_subscriber::{EnvFilter, util::SubscriberInitExt};

#[derive(Clone, Default)]
pub(super) struct Capture(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Capture {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Capture {
    pub(super) fn lines(&self) -> Vec<Value> {
        let output = String::from_utf8(self.0.lock().unwrap().clone()).unwrap();
        output
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

/// What SQLx asks after every statement (`sqlx::query`, Debug, or Warn when
/// slow). The answer is dropped when its event's target is filtered out.
fn statement_log_checks() -> [bool; 2] {
    [log::Level::Debug, log::Level::Warn]
        .map(|level| log::log_enabled!(target: "sqlx::query", level))
}

/// The only test in this crate that installs a global subscriber. Production
/// uses `init`, which also routes the `log` crate through `LogTracer`, and the
/// global dispatcher gives each server callsite an `always` interest, so the
/// macros skip `enabled` and only the per-thread filter state decides.
#[test]
fn server_lines_follow_statement_log_checks_on_the_same_thread() {
    let capture = Capture::default();
    let writer = capture.clone();
    log_subscriber(move || writer.clone(), EnvFilter::new("info")).init();

    let startup_checks = statement_log_checks();
    super::log_listening();
    let request_checks = statement_log_checks();
    let failed = reject(AuthError::Store(Error::Database(None)));
    for response in [failed, StatusCode::OK.into_response()] {
        Observation::start(&Method::GET, "/v1/workspace/bootstrap").record(&response);
    }
    log::warn!(target: "sqlx::query", "slow statement: SELECT secret_column");

    let lines = capture.lines();
    let listening = lines.iter().any(|line| {
        line["target"] == "checklist_server::base"
            && line["fields"]["message"] == "server listening"
    });
    assert!(listening, "no server listening line: {lines:?}");
    // One line for the failed read, none for the quick success.
    let warnings: Vec<_> = lines
        .iter()
        .filter(|line| line["target"] == "checklist_server::browser")
        .collect();
    let [warning] = warnings[..] else {
        panic!("not one browser warning line: {lines:?}")
    };
    assert_eq!(warning["level"], "WARN");
    let fields = &warning["fields"];
    assert_eq!(fields["route"], "Read(Bootstrap)");
    assert_eq!(fields["outcome"], "failed");
    assert_eq!(fields["status"], 503);
    assert_eq!(fields["code"], "STORE_UNAVAILABLE");
    assert_eq!(fields["sqlstate"], "none");
    assert!(!format!("{lines:?}").contains("/v1/"), "{lines:?}");
    assert!(
        lines.iter().all(|line| line["target"]
            .as_str()
            .is_some_and(|target| target.starts_with("checklist_server::"))),
        "{lines:?}"
    );
    // The filters refuse foreign records before the `log` crate formats them.
    assert_eq!([startup_checks, request_checks], [[false; 2]; 2]);
}

#[test]
fn process_identity_init_caches_the_running_executable_digest() {
    let first = checklist_store_runtime::identity::init_process_identity();
    let second = checklist_store_runtime::identity::init_process_identity();
    assert_eq!(first, second);
    let digest = first.executable_sha256.as_deref().expect("cached sha256");
    assert_eq!(digest.len(), 64);
    assert!(
        digest
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    );
    assert!(!first.started_at.is_empty());
    #[cfg(target_os = "linux")]
    {
        assert_eq!(first.fallback_reason(), None);
        let bytes = std::fs::read("/proc/self/exe").expect("read /proc/self/exe");
        let expected: String = ring::digest::digest(&ring::digest::SHA256, &bytes)
            .as_ref()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        assert_eq!(digest, expected);
    }
}

/// The code of one `base/mod.rs` function, from `signature` to its matching closing brace,
/// with comments and string literals removed: a call in another function, a comment or a
/// string does not count as this function's call.
fn function_code(signature: &str) -> String {
    let source = include_str!("mod.rs");
    let start = source
        .find(signature)
        .unwrap_or_else(|| panic!("no `{signature}` in base/mod.rs"));
    let mut chars = source[start..].chars().peekable();
    let (mut code, mut depth) = (String::new(), 0_usize);
    while let Some(next) = chars.next() {
        match next {
            '/' if chars.peek() == Some(&'/') => skip_line(&mut chars),
            '"' => skip_string(&mut chars),
            _ => code.push(next),
        }
        match next {
            '{' => depth += 1,
            '}' => depth -= 1,
            _ => (),
        }
        if next == '}' && depth == 0 {
            return code;
        }
    }
    panic!("`{signature}` has no closing brace in base/mod.rs")
}

fn skip_line(chars: &mut impl Iterator<Item = char>) {
    let _newline = chars.find(|&next| next == '\n');
}

fn skip_string(chars: &mut impl Iterator<Item = char>) {
    let mut escaped = false;
    let _closing = chars.find(|&next| {
        let closing = !escaped && next == '"';
        escaped = !escaped && next == '\\';
        closing
    });
}

/// The HTTP startup path is `run` -> `serve` -> `initialize_process` -> `init_process_identity`,
/// and `serve` caches the identity before it opens the database or binds a listener. Each
/// search covers one function's own code, so removing a call, moving it into another function
/// or leaving it only in a comment fails.
#[test]
fn startup_path_caches_process_identity_before_opening_dependencies() {
    assert!(function_code("pub async fn run()").contains("serve("));
    let serve = function_code("async fn serve(");
    let initialized = serve
        .find("initialize_process();")
        .expect("serve must call initialize_process");
    for dependency in ["dependencies::database(", "bind_listeners("] {
        let opened = serve
            .find(dependency)
            .unwrap_or_else(|| panic!("serve no longer calls {dependency}"));
        assert!(
            initialized < opened,
            "initialize_process must run before {dependency}"
        );
    }
    let initialize = function_code("fn initialize_process()");
    assert!(
        initialize.contains("init_process_identity()"),
        "initialize_process must cache the process identity: {initialize}"
    );
    assert!(
        initialize.contains("log_panic_location(info.location())"),
        "initialize_process must install panic location hook: {initialize}"
    );
}

#[test]
fn panic_hook_logs_location_without_leaking_payloads() {
    let capture = Capture::default();
    let writer = capture.clone();
    let subscriber = log_subscriber(move || writer.clone(), EnvFilter::new("error"));
    let loc = std::panic::Location::caller();
    tracing::subscriber::with_default(subscriber, || {
        super::log_panic_location(Some(loc));
        super::log_panic_location(None);
    });
    let lines = capture.lines();
    assert_eq!(lines.len(), 2, "{lines:?}");
    let with_loc = &lines[0]["fields"];
    assert_eq!(with_loc["message"], "server task panicked");
    assert_eq!(with_loc["file"], loc.file());
    assert_eq!(with_loc["line"], loc.line());
    assert_eq!(with_loc["column"], loc.column());
    let without_loc = &lines[1]["fields"];
    assert_eq!(without_loc["message"], "server task panicked");
    assert!(without_loc.get("file").is_none());
}
