//! 3F's PostgreSQL component gate and shared Swift compatibility observations.

// The shared signed identity fixture also contains helpers used by other gates.
pub use checklist_difftest_support::identity as identity_fixture;
#[path = "activity/scenarios.rs"]
mod scenarios;
#[path = "activity/changes_bounded.rs"]
mod changes_bounded;

const EXPECTED: &str = include_str!("../fixtures/3F/scenarios.json");

fn compare(case: &str, value: serde_json::Value) {
    let expected: serde_json::Value = serde_json::from_str(EXPECTED).unwrap();
    assert_eq!(value, expected[case], "{case}");
    println!("3F {case} {value}");
}

#[checklist_test_pg::pg_test]
async fn boundaries() {
    compare("boundaries", scenarios::boundaries().await);
}

#[checklist_test_pg::pg_test]
async fn hole() {
    compare("hole", scenarios::hole().await);
}

#[checklist_test_pg::pg_test]
async fn designation() {
    compare("designation", scenarios::designation().await);
}

#[checklist_test_pg::pg_test]
async fn health() {
    compare("health", scenarios::health().await);
}

#[checklist_test_pg::pg_test]
async fn scope_and_cached_validator() {
    scenarios::scope_and_cached_validator().await;
}

#[checklist_test_pg::pg_test]
async fn exact_history_hydration() {
    scenarios::exact_history_hydration().await;
}

#[checklist_test_pg::pg_test]
async fn history_corrected() {
    compare(
        "history_corrected",
        scenarios::history_revisions(false).await,
    );
}

#[checklist_test_pg::pg_test]
async fn history_retracted() {
    compare(
        "history_retracted",
        scenarios::history_revisions(true).await,
    );
}

#[checklist_test_pg::pg_test]
async fn history_large_revisions() {
    compare(
        "history_large_revisions",
        scenarios::history_large_revisions().await,
    );
}

#[checklist_test_pg::pg_test]
async fn pickup_response_and_wait() {
    scenarios::pickup_response_and_wait().await;
}

#[checklist_test_pg::pg_test]
async fn health_closes_once() {
    compare(
        "health_closure_orders",
        scenarios::health_closes_once().await,
    );
}

#[checklist_test_pg::pg_test]
async fn empty_replay_sends_ready_for_both_cursor_forms() {
    scenarios::empty_replay_sends_ready_for_both_cursor_forms().await;
}

#[checklist_test_pg::pg_test]
async fn paged_replay_sends_ready_at_the_frontier() {
    scenarios::paged_replay_sends_ready_at_the_frontier().await;
}

#[checklist_test_pg::pg_test]
async fn reset_before_the_frontier_closes_without_ready() {
    scenarios::reset_before_the_frontier_closes_without_ready().await;
}

#[checklist_test_pg::pg_test]
async fn listener_gap_uses_durable_catch_up() {
    scenarios::listener_gap_uses_durable_catch_up().await;
}

#[checklist_test_pg::pg_test]
async fn scoped_backup_history() {
    scenarios::scoped_backup_history().await;
}
