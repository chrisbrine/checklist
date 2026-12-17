//! CL-690 / CL-691 B3 event fences and non-board read plans on PostgreSQL.
//! Kept apart from the `projects` target so each test target stays within its 5,000-line limit.
#[path = "projects/b3_read_plans.rs"]
mod b3_read_plans;
#[path = "projects/event_kind_fence.rs"]
mod event_kind_fence;
#[path = "identity/fixtures.rs"]
pub mod identity_fixture;
#[path = "scenario_support/generic_plan.rs"]
pub(crate) mod generic_plan;

#[tokio::test]
async fn typed_event_fences_skip_null_kind_history() {
    event_kind_fence::skip_null_kind_history().await;
}

#[tokio::test]
async fn event_fence_counters_stay_exact_across_live_writes_and_decrements() {
    b3_read_plans::event_fence_counters_stay_exact().await;
}

#[tokio::test]
async fn b3_non_board_read_plans_use_indexes() {
    b3_read_plans::non_board_read_plans_use_indexes().await;
}
