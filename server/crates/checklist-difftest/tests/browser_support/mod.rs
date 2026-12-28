//! Fresh database and scoped reader setup shared by browser integration suites.

#[path = "../identity_support/agent.rs"]
pub mod fixtures;
#[path = "../browser_reader/net.rs"]
pub mod net;
#[path = "../browser_reader/reader.rs"]
pub mod reader;
#[path = "../browser_reader/seed.rs"]
pub mod seed;

use checklist_domain::identity::encode_secret;
use checklist_store_runtime::identity::BrowserPeer;
use fixtures::{Fixture, Key};
use reader::{LOGIN, ORIGIN, Reader, approve_projects, pair};
use serde_json::Value;

pub(crate) async fn event_fixture() -> Fixture {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    f
}

pub(crate) async fn enroll_projects(f: &Fixture, projects: Value, seed_byte: u8) -> Reader {
    let issuer = uuid::Uuid::new_v4().to_string();
    let key = Key::new();
    let approved = approve_projects(f, &issuer, &key, projects).await;
    let session = encode_secret(&[seed_byte; 16]);
    let peer = BrowserPeer {
        login: LOGIN,
        origin: ORIGIN,
        session: &session,
    };
    Reader {
        credentials: pair(f, &approved, &issuer, &key, peer).await,
        key,
        session,
    }
}
