//! CL-690 event fences on PostgreSQL: typed fences never walk NULL-kind history. Kept apart
//! from the `projects` target so each test target stays within its 5,000-line limit.
#[path = "projects/event_kind_fence.rs"]
mod event_kind_fence;
#[path = "identity/fixtures.rs"]
pub mod identity_fixture;

#[tokio::test]
async fn typed_event_fences_skip_null_kind_history() {
    event_kind_fence::skip_null_kind_history().await;
}
