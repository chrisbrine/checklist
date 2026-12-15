#[path = "pg_seed.rs"]
mod pg_seed;

use super::super::super::{Config, Registry};
use axum::response::IntoResponse;
use checklist_api::activity::StreamAuthority;
use checklist_domain::identity::{Audience, Origin, Permission};
use checklist_store_activity_service::events::{Wake, WakeListener};
use checklist_store_admission::{
    Access, Authorize, Caller, CommandOutcome, IssuerKind, ReceiptBody, ReceiptOutcome, Scope,
    Terminal, TransactionWork, proof::AdmissionKey,
};
use checklist_store_core::{AuthError, Error, Identity, InitialMode};
use checklist_store_runtime::{
    Store,
    identity::{AgentAction, AgentCommand, IdentityService, Mutation, ReceiptLocator},
    queues::WorkerLane,
};
use pg_seed::{VERIFIER, insert_agent, insert_owner, seed_project};
use serde_json::json;
use sqlx::{
    PgConnection, PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::{str::FromStr, sync::Arc, time::Duration};
use tokio::{sync::watch, task::JoinHandle};
use uuid::Uuid;

pub(super) const PROJECT: &str = "cl669-project";
const ADMISSION_KEY: [u8; 32] = [19; 32];

pub(super) type WaitJoin = JoinHandle<(
    Result<super::WaitedReceipt, AuthError>,
    Option<StreamAuthority>,
)>;

pub(super) struct PgFixture {
    pub(super) pool: PgPool,
    pub(super) store: Arc<Store>,
    pub(super) service: Arc<IdentityService>,
    pub(super) registry: Registry,
    pub(super) identity: Identity,
    wakes: JoinHandle<()>,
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
        _db: &mut PgConnection,
        _caller: Caller<'_>,
        _scope: Scope<'_>,
        _access: Access<'_>,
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
        let pool = create_disposable_db(&dsn).await;
        let (identity, store) = init_store(&pool).await;
        seed_project(&pool).await;
        let (wakes, wakes_rx) = spawn_wake_forwarder(&pool).await;
        let (service, registry) = build_registry(&pool, store.clone(), wakes_rx);
        Some(Self {
            pool,
            store,
            service,
            registry,
            identity,
            wakes,
        })
    }

    pub(super) fn tx_count(&self) -> u64 {
        self.store.pool_begin_metrics().0
    }

    pub(super) async fn wait_for_tx_count(&self, target: u64) {
        tokio::time::timeout(Duration::from_secs(5), self.poll_tx_count(target))
            .await
            .expect("timed out waiting for initial receipt wait checks");
    }

    async fn poll_tx_count(&self, target: u64) {
        while self.tx_count() < target {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }

    pub(super) async fn submit_payload_command(
        &self,
        token: &str,
        method: &'static str,
        bytes: &'static [u8],
    ) -> Uuid {
        let (cmd_id, _) = self
            .submit_agent_work(token, method, async move |db| {
                let id = checklist_store_admission::save_payload(db, bytes).await?;
                Ok(TransactionWork::new(CommandOutcome::Complete(
                    Terminal::Success(ReceiptBody::Payload(id)),
                )))
            })
            .await;
        cmd_id
    }

    pub(super) fn spawn_wait(&self, token: &str, op_id: Uuid, wait: Duration) -> WaitJoin {
        let (reg, tok) = (self.registry.clone(), token.to_owned());
        tokio::spawn(async move {
            reg.await_receipt(
                &tok,
                ReceiptLocator::Operation(op_id),
                Some(PROJECT),
                Some(wait),
                None,
            )
            .await
        })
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
        let (cmd_id, receipt) = self
            .submit_agent_work(token, method, async |_| {
                Ok(TransactionWork::new(CommandOutcome::Queue {
                    intent: ReceiptBody::Inline(json!({"step":"queued"})),
                }))
            })
            .await;
        let ReceiptOutcome::Operation(op) = receipt.outcome else {
            panic!("expected queued operation");
        };
        (cmd_id.to_string(), op.id)
    }

    async fn submit_agent_work<F>(
        &self,
        token: &str,
        method: &'static str,
        apply: F,
    ) -> (Uuid, checklist_store_admission::Receipt)
    where
        F: for<'db> AsyncFnMut(
            &'db mut PgConnection,
        ) -> Result<TransactionWork<CommandOutcome>, Error>,
    {
        let admitted = self.service.mint(token, Audience::Agent).await.unwrap();
        let cmd_id = admitted.command_id.to_string();
        let args = json!({"project_id": PROJECT, "command_id": cmd_id});
        let action = AgentAction {
            method,
            capability: method,
            role: "worker",
            permission: Permission::Write,
        };
        let command = AgentCommand {
            project: PROJECT,
            action,
            mutation: Mutation {
                command_id: &cmd_id,
                admission: Some(admitted.proof()),
                signature: None,
            },
            args: &args,
        };
        let receipt = self
            .service
            .submit_agent(token, command, apply)
            .await
            .unwrap();
        (admitted.command_id.as_uuid(), receipt)
    }

    pub(super) async fn complete_op(&self, agent_id: &str, op_id: Uuid, terminal: Terminal) {
        let lane = WorkerLane {
            kind: "operation",
            machine_id: None,
            owner: Uuid::new_v4(),
        };
        let leases = self.store.claim_jobs(&lane, 8).await.unwrap();
        let lease = leases
            .into_iter()
            .find(|lease| lease.target_id == op_id.to_string())
            .expect("queued operation lease");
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
        let run = self
            .store
            .start_operation(caller, scope, op_id, &lease, &AllowAll)
            .await
            .unwrap();
        self.store
            .finish_operation((caller, scope), &run, &lease, &AllowAll, async move |_| {
                Ok(TransactionWork::new(terminal))
            })
            .await
            .unwrap();
    }
}

async fn create_disposable_db(dsn: &str) -> PgPool {
    let options = PgConnectOptions::from_str(dsn).expect("valid disposable PG URL");
    assert_eq!(options.get_host(), "127.0.0.1");
    let control = PgPoolOptions::new()
        .connect_with(options.clone())
        .await
        .unwrap();
    let db_name = format!("cl669_{}", Uuid::new_v4().simple());
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {db_name}")))
        .execute(&control)
        .await
        .unwrap();
    control.close().await;
    PgPoolOptions::new()
        .connect_with(options.database(&db_name))
        .await
        .unwrap()
}

async fn init_store(pool: &PgPool) -> (Identity, Arc<Store>) {
    let identity = Identity {
        server_id: Uuid::new_v4(),
        incarnation: Uuid::new_v4(),
    };
    Store::migrate(pool).await.unwrap();
    Store::initialize(pool, identity, InitialMode::Writable)
        .await
        .unwrap();
    let store = Arc::new(Store::for_verified_primary(
        pool.clone(),
        identity,
        AdmissionKey::new(&ADMISSION_KEY),
    ));
    store.prepare_event_window().await.unwrap();
    (identity, store)
}

async fn spawn_wake_forwarder(pool: &PgPool) -> (JoinHandle<()>, watch::Receiver<()>) {
    let (notify, wakes_rx) = watch::channel(());
    let listener = WakeListener::connect_pool(pool).await.unwrap();
    (tokio::spawn(forward_wakes(listener, notify)), wakes_rx)
}

async fn forward_wakes(mut listener: WakeListener, notify: watch::Sender<()>) {
    while let Ok(wake) = listener.next().await {
        if matches!(wake, Wake::Changes | Wake::Jobs) {
            notify.send_replace(());
        }
    }
}

fn build_registry(
    pool: &PgPool,
    store: Arc<Store>,
    wakes_rx: watch::Receiver<()>,
) -> (Arc<IdentityService>, Registry) {
    let origin = Origin::parse("https://cl669.test").unwrap();
    let (service, _) = IdentityService::new(store.clone(), origin.clone(), &VERIFIER, 1).unwrap();
    let service = Arc::new(service);
    let registry = Registry::new(
        Config {
            pool: pool.clone(),
            store,
            identity: service.clone(),
            verifier: VERIFIER,
            cursor_key: [11; 32],
            key_version: 1,
            origin,
            transfer_origin: None,
            objects: None,
        },
        wakes_rx,
        |_, v| v.to_string().into_response(),
        |_, s| s.to_owned().into_response(),
        |_, _| None,
    );
    (service, registry)
}
