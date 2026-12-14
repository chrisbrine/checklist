//! CL-626: send a container route conflict (CL-606) to the server once, as one
//! owner notice.
//!
//! The server keeps one notice for each container, directory and route set; this
//! process sends each set once. A failed send only logs, and the channel serves as
//! usual: the report adds no restriction.

use checklist_client::commands::{BrokerBinding, ConflictRoute, Machine, RouteConflictReport};
use std::{
    collections::BTreeSet,
    sync::{Mutex, PoisonError},
    time::Duration,
};

const REPORT_TIMEOUT: Duration = Duration::from_secs(5);
/// Route sets this process remembers; past this bound only the journal line remains.
const REMEMBERED: usize = 256;
static REPORTED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// True only when this channel's repo-bound approved workspace is one of `routes`.
fn participates(repo_bound: bool, issuer: &str, workspace: &str, routes: &[ConflictRoute]) -> bool {
    repo_bound
        && routes
            .iter()
            .any(|route| route.issuer == issuer && route.workspace == workspace)
}

/// Log the CL-606 conflict line and return `Some((dir, routes))` only when this
/// channel's repo-bound approved workspace participates in the conflict.
pub fn log_and_filter(
    (container, repo_bound, issuer, workspace): (&str, bool, &str, &str),
    dir: String,
    routes: Vec<ConflictRoute>,
) -> Option<(String, Vec<ConflictRoute>)> {
    let summary = ConflictRoute::summary(&routes);
    eprintln!(
        "checklist-container-host: route conflict container={container} dir={dir} routes={summary}; each provider keeps its route (CL-606)"
    );
    participates(repo_bound, issuer, workspace, &routes).then_some((dir, routes))
}

/// Send the route conflict once per reporting workspace when this channel participates.
pub async fn report_participant(
    machine: &Machine,
    binding: &BrokerBinding,
    (container, repo_bound, issuer, workspace): (&str, bool, &str, &str),
    (dir, routes): &(String, Vec<ConflictRoute>),
) {
    if !participates(repo_bound, issuer, workspace, routes) {
        return;
    }
    let report = RouteConflictReport {
        binding: binding.clone(),
        container: container.to_owned(),
        dir: dir.clone(),
        routes: routes.clone(),
    };
    report_once(machine, &report).await;
}

/// Send `report` with the reporting issuer's machine credential, once per
/// reporting workspace and route set.
async fn report_once(machine: &Machine, report: &RouteConflictReport) {
    let Some(id) = report.dedup_key().ok().filter(|id| remember(id)) else {
        return;
    };
    let sent = tokio::time::timeout(REPORT_TIMEOUT, machine.report_route_conflict(report));
    let error = match sent.await {
        Ok(Ok(_)) => return,
        Ok(Err(error)) => error.to_string(),
        Err(_) => "timed out".to_owned(),
    };
    forget(&id);
    eprintln!("checklist-container-host: route conflict notice not sent: {error}");
}

fn remember(id: &str) -> bool {
    let mut reported = REPORTED.lock().unwrap_or_else(PoisonError::into_inner);
    reported.len() < REMEMBERED && reported.insert(id.to_owned())
}

fn forget(id: &str) {
    REPORTED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(id);
}

#[cfg(test)]
mod tests {
    use super::{forget, remember};

    #[test]
    fn each_route_set_is_sent_once_until_a_send_fails() {
        let id = "route-conflict:remember-fixture";
        assert!(remember(id));
        assert!(!remember(id), "a repeated route set is not sent again");
        forget(id);
        assert!(remember(id), "a failed send lets a later channel retry");
        forget(id);
    }
}
