//! CL-1007 live PostgreSQL 19 regression tests covering epic statement_timeout
//! restoration, ALLOCATE_EVENTS inline pg_notify, OwnerDevice transient retry,
//! submit_once combined probes, work_health freshness, batched fences, worker
//! leases, idle retention sweep behavior, and secondary pool idle eviction.

#[path = "cl1007_regressions/cache_and_fences.rs"]
mod cache_and_fences;
#[path = "cl1007_regressions/locking_and_replay.rs"]
mod locking_and_replay;
#[path = "cl1007_regressions/workers_and_pools.rs"]
mod workers_and_pools;

use checklist_store_admission::{Access, Authorize, Caller, Scope, proof::AdmissionKey};
use checklist_store_core::{Error, Identity, InitialMode};
use checklist_store_runtime::Store;
use sqlx::{
    AssertSqlSafe, PgConnection, PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::str::FromStr;
use uuid::Uuid;

pub(crate) const PROJECT: &str = "cl1007-project";
pub(crate) const ACTOR: &str = "cl1007-principal";
pub(crate) const ISSUER: &str = "cl1007-issuer";
pub(crate) const OWNER_DEVICE: &str = "cl1007-owner-device";
pub(crate) const OWNER_PRINCIPAL: &str = "cl1007-owner-principal";
pub(crate) const PROJECT_SCOPE: Scope<'static> = Scope::Project {
    id: PROJECT,
    grant_generation: 1,
};

pub(crate) struct TestPolicy {
    pub(crate) allow_setup: bool,
}

impl Authorize for TestPolicy {
    async fn authorize(
        &self,
        _db: &mut PgConnection,
        caller: Caller<'_>,
        _scope: Scope<'_>,
        _access: Access<'_>,
    ) -> Result<(), Error> {
        match caller {
            Caller::Issuer { .. } => Ok(()),
            Caller::Setup { .. } if self.allow_setup => Ok(()),
            Caller::Setup { .. } => Err(Error::Unauthorized),
        }
    }
}

pub(crate) const ALLOW_ISSUER: TestPolicy = TestPolicy { allow_setup: false };

pub(crate) struct Fixture {
    pub(crate) store: Store,
    pub(crate) pool: PgPool,
    pub(crate) url: String,
}

impl Fixture {
    pub(crate) async fn open() -> Option<Self> {
        let dsn = std::env::var("CHECKLIST_STORE_TEST_DATABASE_URL")
            .or_else(|_| std::env::var("CHECKLIST_TEST_DATABASE_URL"))
            .ok()?;
        let url = create_test_database(&dsn).await;
        let pool = PgPoolOptions::new()
            .max_connections(8)
            .connect(&url)
            .await
            .unwrap();
        let identity = Identity {
            server_id: Uuid::new_v4(),
            incarnation: Uuid::new_v4(),
        };
        Store::migrate(&pool, checklist_store_migrations::migrator())
            .await
            .unwrap();
        Store::initialize(&pool, identity, InitialMode::Writable)
            .await
            .unwrap();
        let key = [7u8; 32];
        let store = Store::for_verified_primary(pool.clone(), identity, AdmissionKey::new(&key));
        store.prepare_event_window().await.unwrap();
        seed_project(&pool, PROJECT, "CL7").await;
        seed_issuer(&pool, ISSUER, ACTOR, "agent_session", PROJECT).await;
        seed_issuer(
            &pool,
            OWNER_DEVICE,
            OWNER_PRINCIPAL,
            "owner_device",
            PROJECT,
        )
        .await;
        Some(Self { store, pool, url })
    }
}

async fn create_test_database(dsn: &str) -> String {
    let opts = PgConnectOptions::from_str(dsn).expect("valid disposable PG URL");
    assert_eq!(opts.get_host(), "127.0.0.1");
    let admin = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(opts.clone())
        .await
        .unwrap();
    let db_name = format!("cl1007_{}", Uuid::new_v4().simple());
    sqlx::raw_sql(AssertSqlSafe(format!("CREATE DATABASE {db_name}")))
        .execute(&admin)
        .await
        .unwrap();
    admin.close().await;
    format!(
        "postgresql://postgres@127.0.0.1:{}/{db_name}?sslmode=disable",
        opts.get_port()
    )
}

pub(crate) async fn seed_project(pool: &PgPool, id: &str, prefix: &str) {
    sqlx::query(
        "INSERT INTO checklist.projects
            (id,revision,name,key_prefix,agent_rule_changes,policy_revision,
             taxonomy_revision,settings_revision,context_revision,closed_days,
             done_evidence_enabled,next_ticket_number,next_epic_number,next_triage_number)
         VALUES ($1,1,$1,$2,'allowed',1,1,1,1,1,true,1,1,1)",
    )
    .bind(id)
    .bind(prefix)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO checklist.project_removal_fences VALUES ($1,0)")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO checklist.project_work_fences VALUES ($1)")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO checklist.epics(project_id,id,key,revision,name)
         VALUES ($1,'ep-1',$2 || '-E1',1,'Default')",
    )
    .bind(id)
    .bind(prefix)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.statuses(project_id,id,name,category,revision,sort_order)
         VALUES ($1,'st-queued','Queued','queued',1,1),
                ($1,'st-active','In progress','active',1,2),
                ($1,'st-review','Review','review',1,3),
                ($1,'st-done','Done','done',1,4)",
    )
    .bind(id)
    .execute(pool)
    .await
    .unwrap();
}

pub(crate) async fn seed_issuer(
    pool: &PgPool,
    issuer_id: &str,
    principal: &str,
    kind: &str,
    project: &str,
) {
    sqlx::query(
        "INSERT INTO checklist.issuer_bindings(id,principal,kind,generation,created_at)
         VALUES ($1,$2,$3,1,clock_timestamp())
         ON CONFLICT (id) DO NOTHING",
    )
    .bind(issuer_id)
    .bind(principal)
    .bind(kind)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.project_grants(project_id,issuer_id,generation,capabilities)
         VALUES ($1,$2,1,'{}'::jsonb)
         ON CONFLICT (project_id,issuer_id) DO NOTHING",
    )
    .bind(project)
    .bind(issuer_id)
    .execute(pool)
    .await
    .unwrap();
}
