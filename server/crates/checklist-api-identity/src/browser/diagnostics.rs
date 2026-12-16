//! One warning line for each refused, failed or slow request on private browser
//! ingress (CL-692). It names a fixed route kind, the status, the refusal code, the
//! SQLSTATE and the elapsed time, never a path, query, header, project, ticket or body.
//! The line uses the server's target, so the server's log filter, which admits only
//! `checklist_server::` targets, writes it.

use axum::{http::Method, response::Response};
use checklist_store_runtime::identity::browser_protocol::{ReadKind, ReadPath};
use std::time::{Duration, Instant};

/// A browser request that takes this long is logged even when it succeeds.
const SLOW: Duration = Duration::from_secs(2);
const LOG_TARGET: &str = "checklist_server::browser";

/// The fixed refusal code and SQLSTATE behind a refused browser response.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Refusal {
    code: &'static str,
    sqlstate: Option<[u8; 5]>,
}

impl Refusal {
    pub(super) fn new(code: &'static str, sqlstate: Option<&str>) -> Self {
        let sqlstate = sqlstate.and_then(|state| state.as_bytes().try_into().ok());
        Self { code, sqlstate }
    }

    fn sqlstate(&self) -> &str {
        self.sqlstate
            .as_ref()
            .and_then(|state| std::str::from_utf8(state).ok())
            .unwrap_or("none")
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Route {
    Read(ReadKind),
    OwnerWrite,
    Other,
}

/// A browser request whose outcome is logged once its response exists.
pub struct Observation {
    route: Route,
    started: Instant,
}

impl Observation {
    pub fn start(method: &Method, path: &str) -> Self {
        let route = if super::owner_route(method, path) {
            Route::OwnerWrite
        } else {
            match ReadPath::recognize(path) {
                Some(read) if method == Method::GET => Route::Read(read.kind),
                _ => Route::Other,
            }
        };
        Self {
            route,
            started: Instant::now(),
        }
    }

    pub fn record(self, response: &Response) {
        let elapsed = self.started.elapsed();
        let status = response.status().as_u16();
        let Some(outcome) = outcome(status, elapsed) else {
            return;
        };
        let refusal = response.extensions().get::<Refusal>();
        warn(
            self.route,
            outcome,
            status,
            refusal.map_or("none", |found| found.code),
            refusal.map_or("none", Refusal::sqlstate),
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
        );
    }
}

fn outcome(status: u16, elapsed: Duration) -> Option<&'static str> {
    match status {
        500.. => Some("failed"),
        400.. => Some("refused"),
        _ if elapsed >= SLOW => Some("slow"),
        _ => None,
    }
}

fn warn(route: Route, outcome: &str, status: u16, code: &str, sqlstate: &str, elapsed_ms: u64) {
    tracing::warn!(
        target: LOG_TARGET,
        route = ?route, outcome, status, code, sqlstate, elapsed_ms, "browser request"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{http::StatusCode, response::IntoResponse};

    #[test]
    fn routes_are_fixed_labels_without_path_values() {
        let route = |method, path| Observation::start(&method, path).route;
        let read = route(Method::GET, "/v1/projects/p1_616263/tickets");
        assert_eq!(format!("{read:?}"), "Read(Tickets)");
        assert_eq!(route(Method::POST, "/v1/projects"), Route::Other);
        assert_eq!(route(Method::GET, "/v1/unknown/p1_616263"), Route::Other);
        assert_eq!(
            route(Method::POST, "/v1/commands/message_send"),
            Route::OwnerWrite
        );
    }

    #[test]
    fn only_refused_failed_or_slow_requests_are_logged() {
        let quick = Duration::from_millis(40);
        assert_eq!(outcome(200, quick), None);
        assert_eq!(outcome(304, quick), None);
        assert_eq!(outcome(200, SLOW), Some("slow"));
        assert_eq!(outcome(403, quick), Some("refused"));
        assert_eq!(outcome(503, quick), Some("failed"));
    }

    #[test]
    fn refusals_carry_their_fixed_code_and_a_five_character_sqlstate() {
        assert_eq!(Refusal::new("STORE_UNAVAILABLE", Some("57014")).sqlstate(), "57014");
        assert_eq!(Refusal::new("FORBIDDEN", Some("bad")).sqlstate(), "none");
        let response = super::super::reject(checklist_store_core::Error::NotFound.into());
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            response.extensions().get::<Refusal>(),
            Some(&Refusal::new("NOT_FOUND", None))
        );
        let store = super::super::reject(checklist_store_core::AuthError::Store(
            checklist_store_core::Error::Database(None),
        ));
        assert_eq!(
            store.extensions().get::<Refusal>().map(|found| found.code),
            Some("STORE_UNAVAILABLE")
        );
    }

    #[derive(Clone, Default)]
    struct Capture(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for Capture {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn observe(capture: &Capture, responses: [Response; 2]) {
        let writer = capture.clone();
        let subscriber = tracing_subscriber::fmt()
            .json()
            .with_writer(move || writer.clone())
            .finish();
        let record = |response: Response| {
            Observation::start(&Method::GET, "/v1/workspace/bootstrap").record(&response);
        };
        tracing::subscriber::with_default(subscriber, || responses.into_iter().for_each(record));
    }

    #[test]
    fn a_failed_read_writes_one_server_line_and_a_quick_success_writes_none() {
        let capture = Capture::default();
        let failed = super::super::reject(checklist_store_core::AuthError::Store(
            checklist_store_core::Error::Database(None),
        ));
        observe(&capture, [failed, StatusCode::OK.into_response()]);
        let output = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
        let lines: Vec<serde_json::Value> = output
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines.len(), 1, "{output}");
        assert_eq!(lines[0]["target"], LOG_TARGET);
        assert!(LOG_TARGET.starts_with("checklist_server::"));
        let fields = &lines[0]["fields"];
        assert_eq!(fields["route"], "Read(Bootstrap)");
        assert_eq!(fields["outcome"], "failed");
        assert_eq!(fields["status"], 503);
        assert_eq!(fields["code"], "STORE_UNAVAILABLE");
        assert_eq!(fields["sqlstate"], "none");
        assert!(!output.contains("/v1/"));
    }
}
