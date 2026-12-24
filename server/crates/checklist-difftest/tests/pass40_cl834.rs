//! CL-834: work health checks do not starve behind >16 overdue waits, keep
//! worker turns bounded under project/row locks, and observe tickets remapped
//! to active statuses on status retirement.

#[path = "identity/fixtures.rs"]
pub mod identity_fixture;

#[path = "pass40_cl834/fixture.rs"]
mod fixture;
#[path = "pass40_cl834/locks.rs"]
mod locks;
#[path = "pass40_cl834/retire.rs"]
mod retire;
#[path = "pass40_cl834/waits.rs"]
mod waits;

#[tokio::test]
async fn overdue_reported_waits_do_not_starve_later_due_tickets() {
    waits::run().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn locked_project_and_locked_ticket_row_keep_turn_bounded() {
    locks::run().await;
}

#[tokio::test]
async fn retired_status_remap_observes_never_observed_ticket_without_other_changes() {
    retire::run().await;
}
