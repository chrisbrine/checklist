//! Fresh database and scoped reader setup shared by browser integration suites.

pub use checklist_difftest_support::browser::{net, reader, seed};
pub use checklist_difftest_support::identity as fixtures;

use fixtures::Fixture;

pub(crate) async fn event_fixture() -> Fixture {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    f
}
