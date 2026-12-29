//! Fresh database and scoped reader setup shared by browser integration suites.

#[path = "../identity_support/agent.rs"]
pub mod fixtures;
#[path = "../browser_reader/net.rs"]
pub mod net;
#[path = "../browser_reader/reader.rs"]
pub mod reader;
#[path = "../browser_reader/seed.rs"]
pub mod seed;

use fixtures::Fixture;
use reader::{LOGIN, ORIGIN, Reader};

pub(crate) async fn event_fixture() -> Fixture {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    f
}
