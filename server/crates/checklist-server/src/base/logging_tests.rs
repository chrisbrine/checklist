use super::log_subscriber;
use axum::{
    http::{Method, StatusCode},
    response::IntoResponse,
};
use checklist_api::browser::{Observation, reject};
use checklist_store_core::{AuthError, Error};
use serde_json::Value;
use std::sync::{Arc, Mutex};
// The `log` crate as SQLx uses it: SQLx enables tracing's `log` feature, and
// tracing's own macros expand to `tracing::log`.
use tracing::log;
use tracing_subscriber::{EnvFilter, util::SubscriberInitExt};

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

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
    fn lines(&self) -> Vec<Value> {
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
fn server_startup_process_identity_caches_running_executable() {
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

#[test]
fn serve_initializes_process_identity_before_opening_dependencies() {
    let source = include_str!("mod.rs");
    let serve_body = source.split("async fn serve(").nth(1).unwrap();
    let init_pos = serve_body.find("initialize_process();").unwrap();
    let db_pos = serve_body.find("dependencies::database(").unwrap();
    let bind_pos = serve_body.find("bind_listeners(").unwrap();
    assert!(init_pos < db_pos);
    assert!(init_pos < bind_pos);
    let init_body = source.split("fn initialize_process()").nth(1).unwrap();
    assert!(init_body.contains("init_process_identity()"));
}
