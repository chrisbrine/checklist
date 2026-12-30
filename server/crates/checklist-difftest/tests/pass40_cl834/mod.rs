//! CL-834: work health checks do not starve behind >16 overdue waits, keep
//! worker turns bounded under project/row locks, and observe tickets remapped
//! to active statuses on status retirement.

pub(crate) use checklist_difftest_support::identity as identity_fixture;

#[path = "fixture.rs"]
mod fixture;
#[path = "locks.rs"]
mod locks;
#[path = "retire.rs"]
mod retire;
#[path = "waits.rs"]
mod waits;

#[checklist_test_pg::pg_test]
async fn overdue_reported_waits_do_not_starve_later_due_tickets() {
    waits::run().await;
}

#[checklist_test_pg::pg_test(flavor = "multi_thread", worker_threads = 4)]
async fn locked_project_and_locked_ticket_row_keep_turn_bounded() {
    locks::run().await;
}

#[checklist_test_pg::pg_test]
async fn retired_status_remap_observes_never_observed_ticket_without_other_changes() {
    retire::run().await;
}
