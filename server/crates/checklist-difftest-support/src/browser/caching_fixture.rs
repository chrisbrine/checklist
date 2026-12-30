//! Template-cloned disposable PostgreSQL 19 fixture with wire-level protocol counting.

#[path = "caching_seed.rs"]
mod seed;

pub use super::wire_proxy::{WireCounts, WireProxy};
use crate::identity::{Fixture, disposable_endpoint};
use checklist_store_core::{Identity, InitialMode};
use checklist_store_identity::Credentials;
use checklist_store_runtime::{Store, identity::BrowserRequest};
use seed::{clone_credentials, enroll_agent, enroll_browser, seed_project_and_ticket};
use sqlx::{
    Connection, PgConnection,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::{
    collections::HashMap,
    process,
    sync::{Arc, Mutex, OnceLock, PoisonError, atomic::AtomicUsize},
};
use tokio::sync::{Mutex as AsyncMutex, OnceCell};
use uuid::Uuid;

struct MeasuredTemplate {
    db: String,
    identity: Identity,
    owner_pkcs8: Vec<u8>,
    recovery_pkcs8: Vec<u8>,
    owner: Credentials,
    machine_issuer: String,
    agent: Credentials,
    browser_issuer: String,
    browser: Credentials,
    browser_session: String,
}

type MeasuredSlot = (OnceCell<MeasuredTemplate>, AsyncMutex<()>);

pub struct MeasuredFixture {
    pub f: Fixture,
    pub proxy: WireProxy,
    pub machine_issuer: String,
    pub agent: Credentials,
    pub browser_issuer: String,
    pub browser: Credentials,
    pub browser_session: String,
    pub ticket_id: String,
}

impl MeasuredFixture {
    pub async fn new() -> Self {
        Self::with_connections(1).await
    }

    pub async fn with_connections(max_connections: u32) -> Self {
        let endpoint = disposable_endpoint();
        let (tpl, db) = clone_measured_database(&endpoint).await;
        let proxy = WireProxy::start(&endpoint).await;
        let pool = PgPoolOptions::new()
            .max_connections(max_connections)
            .connect_with(proxy.connect_options(&endpoint, &db))
            .await
            .unwrap();
        let f = Fixture::from_seed(
            pool,
            tpl.identity,
            &tpl.owner_pkcs8,
            &tpl.recovery_pkcs8,
            clone_credentials(&tpl.owner),
            Arc::new(AtomicUsize::new(0)),
        );
        Self {
            f,
            proxy,
            machine_issuer: tpl.machine_issuer.clone(),
            agent: clone_credentials(&tpl.agent),
            browser_issuer: tpl.browser_issuer.clone(),
            browser: clone_credentials(&tpl.browser),
            browser_session: tpl.browser_session.clone(),
            ticket_id: "ticket-cache-1".into(),
        }
    }

    pub fn browser_request(&self) -> BrowserRequest {
        BrowserRequest {
            access: self.browser.access_token.clone(),
            login: "cache-reader".into(),
            origin: "https://checklist-web.nalgrove.home.arpa:8444".into(),
            session: self.browser_session.clone(),
        }
    }
}

/// Process-wide background Tokio runtime for read-only shared fixtures across tests.
pub fn shared_ro_runtime() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("shared ro runtime")
    })
}

async fn clone_measured_database(ep: &PgConnectOptions) -> (&'static MeasuredTemplate, String) {
    static SLOTS: OnceLock<Mutex<HashMap<String, &'static MeasuredSlot>>> = OnceLock::new();
    let key = format!(
        "{}:{}:{}:{}",
        ep.get_host(),
        ep.get_port(),
        ep.get_username(),
        ep.get_database().unwrap_or_default()
    );
    let slot: &'static MeasuredSlot = *SLOTS
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .entry(key)
        .or_insert_with(|| Box::leak(Box::new((OnceCell::new(), AsyncMutex::new(())))));
    let tpl = slot
        .0
        .get_or_init(|| Box::pin(build_measured_template(ep)))
        .await;
    let _guard = slot.1.lock().await;
    let db = checklist_test_pg::clone_from_template(ep, &tpl.db, "measured").await;
    (tpl, db)
}

async fn build_measured_template(ep: &PgConnectOptions) -> MeasuredTemplate {
    let tpl_db =
        checklist_test_pg::clone_migrated_database(ep, &format!("measured_tpl_{}", process::id()))
            .await;
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect_with(ep.clone().database(&tpl_db))
        .await
        .unwrap();
    let identity = Identity {
        server_id: Uuid::new_v4(),
        incarnation: Uuid::new_v4(),
    };
    Store::initialize(&pool, identity, InitialMode::Writable)
        .await
        .unwrap();
    let (f, owner_pkcs8, recovery_pkcs8) =
        Fixture::with_owner_material(pool.clone(), identity, Arc::new(AtomicUsize::new(0))).await;
    f.store.prepare_event_window().await.unwrap();
    seed_project_and_ticket(&f).await;
    let (machine_issuer, agent) = enroll_agent(&f).await;
    let (browser_issuer, browser, browser_session) = enroll_browser(&f).await;
    let owner = clone_credentials(&f.owner);
    drop(f);
    pool.close().await;
    let mut c = PgConnection::connect_with(ep).await.unwrap();
    checklist_test_pg::wait_for_zero_sessions(&mut c, &tpl_db).await;
    let _ = c.close().await;
    MeasuredTemplate {
        db: tpl_db,
        identity,
        owner_pkcs8,
        recovery_pkcs8,
        owner,
        machine_issuer,
        agent,
        browser_issuer,
        browser,
        browser_session,
    }
}
