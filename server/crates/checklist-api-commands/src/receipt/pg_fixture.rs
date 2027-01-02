#[path = "pg_seed.rs"]
mod pg_seed;
#[path = "pg_wakes.rs"]
mod pg_wakes;

use crate::Commands;
use axum::response::IntoResponse;
use checklist_api::activity::StreamAuthority;
use checklist_api_registry_core::{Config, RegistryCore};
use checklist_domain::identity::{Audience, Origin, Permission};
use checklist_store_admission::{
    Access, Authorize, Caller, CommandOutcome, IssuerKind, Receipt, ReceiptBody, ReceiptOutcome,
    Scope, Terminal, TransactionWork, proof::AdmissionKey,
};
use checklist_store_core::{AuthError, Error, Identity, InitialMode};
use checklist_store_runtime::{
    Store,
    identity::{AgentAction, AgentCommand, IdentityService, Mutation, ReceiptLocator},
    queues::WorkerLane,
};
use pg_seed::{VERIFIER, insert_agent, insert_owner, seed_project};
use serde_json::json;
use sqlx::{PgConnection, PgPool, postgres::PgConnectOptions, postgres::PgPoolOptions};
use std::sync::{Arc, atomic::AtomicU64, atomic::Ordering};
use std::{str::FromStr, time::Duration};
use tokio::{sync::watch, task::JoinHandle};
use uuid::Uuid;

pub(super) const PROJECT: &str = "cl669-project";
const ADMISSION_KEY: [u8; 32] = [19; 32];
type WaitResult = (
    Result<super::WaitedReceipt, AuthError>,
    Option<StreamAuthority>,
);
pub(super) type WaitJoin = JoinHandle<WaitResult>;

pub(super) struct PgFixture {
    pub(super) pool: PgPool,
    reader_pool: PgPool,
    pub(super) store: Arc<Store>,
    worker_store: Arc<Store>,
    pub(super) service: Arc<IdentityService>,
    pub(super) registry: Commands,
    pub(super) identity: Identity,
    wakes: JoinHandle<()>,
    wakes_rx: watch::Receiver<()>,
    cache_advances: Arc<AtomicU64>,
}

impl Drop for PgFixture {
    fn drop(&mut self) {
        self.wakes.abort();
    }
}

struct AllowAll;
impl Authorize for AllowAll {
    async fn authorize(
        &self,
        _: &mut PgConnection,
        _: Caller<'_>,
        _: Scope<'_>,
        _: Access<'_>,
    ) -> Result<(), Error> {
        Ok(())
    }
}

impl PgFixture {
    pub(super) async fn open() -> Option<Self> {
        let Ok(dsn) = std::env::var("CHECKLIST_TEST_DATABASE_URL") else {
            eprintln!("cl669 pg test skipped: CHECKLIST_TEST_DATABASE_URL unset");
            return None;
        };
        let (pool, reader_pool) = create_disposable_db(&dsn).await;
        let (identity, store, worker_store) = init_store(&pool, &reader_pool).await;
        seed_project(&pool).await;
        let (wakes, wakes_rx, cache_advances) =
            pg_wakes::spawn_wake_forwarder(&pool, worker_store.clone()).await;
        let (service, registry) = build_registry(&reader_pool, store.clone(), wakes_rx.clone());
        Some(Self {
            pool,
            reader_pool,
            store,
            worker_store,
            service,
            registry,
            identity,
            wakes,
            wakes_rx,
            cache_advances,
        })
    }

    pub(super) fn tx_count(&self) -> u64 {
        self.store.pool_begin_metrics().0
    }

    pub(super) fn cache_advance_count(&self) -> u64 {
        self.cache_advances.load(Ordering::Relaxed)
    }

    async fn poll_until_parked(&self, target: u64) {
        while self.tx_count() < target
            || !usize::try_from(self.reader_pool.size())
                .is_ok_and(|sz| sz > 0 && self.reader_pool.num_idle() == sz)
        {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }

    pub(super) async fn wait_until_parked(&self, target: u64) {
        tokio::time::timeout(Duration::from_secs(5), self.poll_until_parked(target))
            .await
            .expect("timed out waiting for initial receipt wait checks");
        tokio::task::yield_now().await;
    }

    pub(super) async fn submit_payload_command(
        &self,
        token: &str,
        method: &'static str,
        bytes: &'static [u8],
    ) -> Uuid {
        self.submit_agent_work(token, method, async move |db| {
            let id = checklist_store_admission::save_payload(db, bytes).await?;
            let term = Terminal::Success(ReceiptBody::Payload(id));
            Ok(TransactionWork::new(CommandOutcome::Complete(term)))
        })
        .await
        .0
    }

    pub(super) fn spawn_wait(&self, token: &str, op_id: Uuid, wait: Duration) -> WaitJoin {
        let (reg, tok) = (self.registry.clone(), token.to_owned());
        let (loc, p) = (ReceiptLocator::Operation(op_id), Some(PROJECT));
        tokio::spawn(async move { reg.await_receipt(&tok, loc, p, Some(wait), None).await })
    }

    pub(super) async fn seed_agent(&self, id: &str, caps: &[&str]) -> String {
        let mut tx = self.pool.begin().await.unwrap();
        let token = insert_agent(&mut tx, self.identity, id, caps).await;
        tx.commit().await.unwrap();
        token
    }

    pub(super) async fn seed_owner(&self, device_id: &str, principal: &str, grant: bool) -> String {
        let mut tx = self.pool.begin().await.unwrap();
        let token = insert_owner(&mut tx, self.identity, device_id, principal, grant).await;
        tx.commit().await.unwrap();
        token
    }

    pub(super) async fn enqueue_agent_op(
        &self,
        token: &str,
        method: &'static str,
    ) -> (String, Uuid) {
        let mut wakes = self.wakes_rx.clone();
        wakes.borrow_and_update();
        let (cmd_id, receipt) = self
            .submit_agent_work(token, method, async |_| {
                let intent = ReceiptBody::Inline(json!({"step":"queued"}));
                Ok(TransactionWork::new(CommandOutcome::Queue { intent }))
            })
            .await;
        let ReceiptOutcome::Operation(op) = receipt.outcome else {
            panic!("expected queued operation");
        };
        tokio::time::timeout(Duration::from_secs(2), wakes.changed())
            .await
            .expect("timed out waiting for enqueue wake notification")
            .expect("wake forwarder stopped");
        (cmd_id.to_string(), op.id)
    }

    async fn submit_agent_work<F>(&self, tok: &str, m: &'static str, apply: F) -> (Uuid, Receipt)
    where
        F: for<'db> AsyncFnMut(
            &'db mut PgConnection,
        ) -> Result<TransactionWork<CommandOutcome>, Error>,
    {
        let action = AgentAction {
            method: m,
            capability: m,
            role: "worker",
            permission: Permission::Write,
        };
        self.submit_action(tok, action, apply).await
    }

    pub(super) async fn submit_action<F>(
        &self,
        tok: &str,
        action: AgentAction,
        apply: F,
    ) -> (Uuid, Receipt)
    where
        F: for<'db> AsyncFnMut(
            &'db mut PgConnection,
        ) -> Result<TransactionWork<CommandOutcome>, Error>,
    {
        let adm = self.service.mint(tok, Audience::Agent).await.unwrap();
        let cid = adm.command_id.to_string();
        let args = json!({"project_id": PROJECT, "command_id": cid});
        let mutation = Mutation {
            command_id: &cid,
            admission: Some(adm.proof()),
            signature: None,
        };
        let cmd = AgentCommand {
            project: PROJECT,
            action,
            mutation,
            args: &args,
        };
        let r = self.service.submit_agent(tok, cmd, apply).await.unwrap();
        (adm.command_id.as_uuid(), r)
    }

    pub(super) async fn complete_op(&self, agent_id: &str, op_id: Uuid, terminal: Terminal) {
        let lane = WorkerLane {
            kind: "operation",
            machine_id: None,
            owner: Uuid::new_v4(),
        };
        let (w, target) = (&self.worker_store, op_id.to_string());
        let leases = w.claim_jobs(&lane, 8).await.unwrap();
        let lease = leases
            .into_iter()
            .find(|l| l.target_id == target)
            .expect("lease");
        let caller = Caller::Issuer {
            principal: agent_id,
            id: agent_id,
            kind: IssuerKind::AgentSession,
            generation: 1,
            authority_epoch: 1,
        };
        let scope = Scope::Project {
            id: PROJECT,
            grant_generation: 1,
        };
        let run = w
            .start_operation(caller, scope, op_id, &lease, &AllowAll)
            .await
            .unwrap();
        w.finish_operation((caller, scope), &run, &lease, &AllowAll, async move |_| {
            Ok(TransactionWork::new(terminal))
        })
        .await
        .unwrap();
    }
}

async fn create_disposable_db(dsn: &str) -> (PgPool, PgPool) {
    let opts = PgConnectOptions::from_str(dsn).expect("valid disposable PG URL");
    assert_eq!(opts.get_host(), "127.0.0.1");
    let control = PgPoolOptions::new()
        .connect_with(opts.clone())
        .await
        .unwrap();
    let db_name = format!("cl669_{}", Uuid::new_v4().simple());
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {db_name}")))
        .execute(&control)
        .await
        .unwrap();
    control.close().await;
    let db = opts.database(&db_name);
    let p1 = PgPoolOptions::new().connect_with(db.clone()).await.unwrap();
    (p1, PgPoolOptions::new().connect_with(db).await.unwrap())
}

async fn init_store(pool: &PgPool, reader_pool: &PgPool) -> (Identity, Arc<Store>, Arc<Store>) {
    let id = Identity {
        server_id: Uuid::new_v4(),
        incarnation: Uuid::new_v4(),
    };
    Store::migrate(pool, checklist_store_migrations::migrator())
        .await
        .unwrap();
    Store::initialize(pool, id, InitialMode::Writable)
        .await
        .unwrap();
    let k = || AdmissionKey::new(&ADMISSION_KEY);
    let worker_store = Arc::new(Store::for_verified_primary(pool.clone(), id, k()));
    let store = Arc::new(Store::for_verified_primary(reader_pool.clone(), id, k()));
    worker_store.prepare_event_window().await.unwrap();
    (id, store, worker_store)
}

fn build_registry(
    pool: &PgPool,
    store: Arc<Store>,
    wakes_rx: watch::Receiver<()>,
) -> (Arc<IdentityService>, Commands) {
    let origin = Origin::parse("https://cl669.test").unwrap();
    let (svc, _) = IdentityService::new(store.clone(), origin.clone(), &VERIFIER, 1).unwrap();
    let svc = Arc::new(svc);
    let cfg = Config {
        pool: pool.clone(),
        store,
        identity: svc.clone(),
        verifier: VERIFIER,
        cursor_key: [11; 32],
        key_version: 1,
        origin,
        transfer_origin: None,
        objects: None,
    };
    let core = RegistryCore::new(
        cfg,
        wakes_rx,
        |_, v| v.to_string().into_response(),
        |_, s| s.to_owned().into_response(),
        |_, _| None,
    );
    (svc, Commands(core))
}
