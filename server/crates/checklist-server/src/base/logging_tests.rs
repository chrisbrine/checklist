use super::log_subscriber;
use axum::{
    http::{Method, StatusCode},
    response::IntoResponse,
};
use checklist_api::browser::Observation;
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
    Observation::start(&Method::GET, "/v1/workspace/bootstrap")
        .record(&StatusCode::SERVICE_UNAVAILABLE.into_response());
    log::warn!(target: "sqlx::query", "slow statement: SELECT secret_column");

    let lines = capture.lines();
    let listening = lines.iter().any(|line| {
        line["target"] == "checklist_server::base"
            && line["fields"]["message"] == "server listening"
    });
    assert!(listening, "no server listening line: {lines:?}");
    let warning = lines
        .iter()
        .find(|line| line["target"] == "checklist_server::browser")
        .unwrap_or_else(|| panic!("no browser warning line: {lines:?}"));
    assert_eq!(warning["level"], "WARN");
    assert_eq!(warning["fields"]["outcome"], "failed");
    assert_eq!(warning["fields"]["status"], 503);
    assert!(
        lines.iter().all(|line| line["target"]
            .as_str()
            .is_some_and(|target| target.starts_with("checklist_server::"))),
        "{lines:?}"
    );
    // The filters refuse foreign records before the `log` crate formats them.
    assert_eq!([startup_checks, request_checks], [[false; 2]; 2]);
}
