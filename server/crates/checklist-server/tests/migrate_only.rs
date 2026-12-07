#![cfg(unix)]

use checklist_store_activity_service::events::{
    EventMonth, RetirementApproval, prepare_event_window, prepare_historical_month,
    retire_event_month,
};
use checklist_store_core::{Error, Identity, InitialMode, Primary};
use sqlx::{PgPool, postgres::PgConnectOptions};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    net::TcpListener,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::{Command, Output},
};
use uuid::Uuid;

const EXE: &str = env!("CARGO_BIN_EXE_checklist-server");

#[test]
fn migrate_only_rejects_extra_arguments() {
    let result = Command::new(EXE)
        .args(["--migrate-only", "unexpected"])
        .env_clear()
        .output()
        .unwrap();
    assert_refused(result, "expected no arguments, --migrate-only");
}

#[tokio::test]
#[ignore = "requires a disposable loopback PostgreSQL with trust authentication"]
async fn migrate_only_uses_its_own_role_and_prints_the_verified_ledger() {
    let fixture = Fixture::new().await;
    assert_refused(fixture.run(None), "invalid migration database URL file");
    assert_refused(
        fixture.run(Some(&fixture.runtime)),
        "database migration failed",
    );
    let first = fixture.run(Some(&fixture.migration));
    assert!(first.status.success(), "{:?}", first.stderr);
    assert!(first.stderr.is_empty());
    let exact_ledger = fixture.ledger().await;
    assert!(!exact_ledger.is_empty());
    assert_eq!(first.stdout, exact_ledger.as_bytes());

    let repeat = fixture.run(Some(&fixture.migration));
    assert!(repeat.status.success(), "{:?}", repeat.stderr);
    assert_eq!(repeat.stdout, first.stdout);
    assert_post_run_ledger_mismatch(&fixture).await;

    sqlx::query(
        "UPDATE public._sqlx_migrations SET checksum = ''::bytea
         WHERE version = (SELECT min(version) FROM public._sqlx_migrations)",
    )
    .execute(&fixture.target)
    .await
    .unwrap();
    assert_refused(
        fixture.run(Some(&fixture.migration)),
        "database migration failed",
    );
}

async fn assert_post_run_ledger_mismatch(fixture: &Fixture) {
    // SQLx reads the ledger while holding a session advisory lock. The exact
    // snapshot is read after SQLx releases the lock and closes its connection.
    sqlx::raw_sql(
        "ALTER TABLE public._sqlx_migrations ENABLE ROW LEVEL SECURITY;
         ALTER TABLE public._sqlx_migrations FORCE ROW LEVEL SECURITY;
         CREATE POLICY migration_snapshot ON public._sqlx_migrations USING (
             EXISTS (SELECT FROM pg_catalog.pg_locks
                     WHERE pid = pg_backend_pid() AND locktype = 'advisory' AND granted)
         );",
    )
    .execute(&fixture.target)
    .await
    .unwrap();
    assert_refused(
        fixture.run(Some(&fixture.migration)),
        "migration ledger does not match this server",
    );
    sqlx::query("ALTER TABLE public._sqlx_migrations DISABLE ROW LEVEL SECURITY")
        .execute(&fixture.target)
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "requires the runbook grants on the disposable PostgreSQL fixture"]
async fn event_partition_routes_use_runtime_login() {
    let pool = PgPool::connect_with(
        PgConnectOptions::new()
            .host("127.0.0.1")
            .port(fixture_port())
            .username("ops_runtime")
            .database("checklist_ops_fix1"),
    )
    .await
    .unwrap();
    let identity = Identity {
        server_id: Uuid::new_v4(),
        incarnation: Uuid::new_v4(),
    };
    checklist_store_core::initialize(&pool, identity, InitialMode::Importing)
        .await
        .unwrap();
    let primary = Primary::for_verified_primary(pool.clone(), identity);
    prepare_event_window(&primary).await.unwrap();
    prepare_event_window(&primary).await.unwrap();

    let month = EventMonth::new(2000, 12u8.try_into().unwrap()).unwrap();
    prepare_historical_month(&primary, month).await.unwrap();
    sqlx::query("UPDATE checklist.installation SET admission_mode = 'writable', event_head = 1")
        .execute(&pool)
        .await
        .unwrap();
    assert!(matches!(
        prepare_historical_month(&primary, month).await,
        Err(Error::Fenced)
    ));
    retire_runtime_month(&pool, &primary, month).await;
}

async fn retire_runtime_month(pool: &PgPool, primary: &Primary, month: EventMonth) {
    let backup = Uuid::new_v4();
    sqlx::raw_sql(
        "INSERT INTO checklist.event_ids VALUES ('fixture', 1, '2000-12-01 00:00:00+00');
         INSERT INTO checklist.events (id, seq, occurred_at, actor, kind, visibility, payload)
             SELECT id, seq, occurred_at, 'fixture', 'fixture', 'project', '{}'
             FROM checklist.event_ids WHERE id = 'fixture';",
    )
    .execute(pool)
    .await
    .unwrap();
    let approval = RetirementApproval {
        identity: primary.identity(),
        month,
        verified_backup: backup,
        covered_head: 1,
    };
    assert!(matches!(
        retire_event_month(primary, &approval).await,
        Err(Error::RetentionUnproved)
    ));
    seed_retirement_proof(pool, &approval).await;
    retire_event_month(primary, &approval).await.unwrap();
    retire_event_month(primary, &approval).await.unwrap();
    let floor: i64 = sqlx::query_scalar("SELECT event_floor FROM checklist.installation")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(floor, 1);
}

async fn seed_retirement_proof(runtime: &PgPool, approval: &RetirementApproval) {
    let migration = PgPool::connect_with(
        (*runtime.connect_options())
            .clone()
            .username("ops_migration"),
    )
    .await
    .unwrap();
    sqlx::query(
        "WITH manifest AS (
             INSERT INTO checklist.objects
                 (id,object_series_id,kind,revision,object_version,bucket,bucket_role,object_key,
                  display_name,size,sha256,state,created_at,updated_at)
             VALUES ($1,$1,'backup_manifest',1,1,'checklist-recovery','operator_recovery',$2,
                     'Synthetic manifest',64,decode(repeat('00',32),'hex'),'available',now(),now())
             RETURNING id,sha256
         ), backup AS (
             INSERT INTO checklist.backup_generations
                 (id,revision,state,created_at,completed_at,verified_at,applied_event_head,manifest_object,manifest_sha256)
             SELECT $1::text,1,'complete',now(),now(),now(),$3,id,sha256 FROM manifest
             RETURNING id
         )
         INSERT INTO checklist.event_partition_retirement_approvals
             (month_start,server_id,incarnation,backup_id,covered_head)
         SELECT DATE '2000-12-01',$4,$5,id,$3 FROM backup",
    )
    .bind(approval.verified_backup)
    .bind(format!("system/backups/{0}/manifest/{0}", approval.verified_backup))
    .bind(approval.covered_head)
    .bind(approval.identity.server_id)
    .bind(approval.identity.incarnation)
    .execute(&migration)
    .await
    .unwrap();
}

struct Fixture {
    target: PgPool,
    settings: PathBuf,
    migration: PathBuf,
    runtime: PathBuf,
    listeners: [TcpListener; 2],
}

impl Fixture {
    async fn new() -> Self {
        let port = fixture_port();
        let scratch = PathBuf::from(std::env::var_os("CHECKLIST_MIGRATION_TEST_SCRATCH").unwrap());
        let target = disposable_target(port).await;
        let migration = scratch.join("migration-url");
        let runtime = scratch.join("runtime-url");
        write_fixture_url(&migration, port, "ops_migration");
        write_fixture_url(&runtime, port, "ops_runtime");
        Self {
            target,
            settings: scratch.join("settings.toml"),
            migration,
            runtime,
            listeners: std::array::from_fn(|_| TcpListener::bind("127.0.0.1:0").unwrap()),
        }
    }

    fn run(&self, migration: Option<&Path>) -> Output {
        let [client, operator] = self
            .listeners
            .each_ref()
            .map(|socket| socket.local_addr().unwrap());
        let mut settings = format!(
            "profile = \"tls\"\nauthority = \"checklist.test\"\nmigrate_on_start = false\n\
             listen_addr = \"{client}\"\noperator_listen_addr = \"{operator}\"\n\
             database_url_file = {:?}\ntls_certificate_file = \"/fixture-missing.pem\"\n\
             tls_key_file = \"/fixture-missing.pem\"\n",
            self.runtime,
        );
        if let Some(path) = migration {
            settings.push_str(&format!("migration_database_url_file = {path:?}\n"));
        }
        fs::write(&self.settings, settings).unwrap();
        Command::new(EXE)
            .arg("--migrate-only")
            .env_clear()
            .env("CHECKLIST_SERVER_CONFIG", &self.settings)
            .output()
            .unwrap()
    }

    async fn ledger(&self) -> String {
        let sql = "SELECT version::text || ':' || encode(checksum,'hex') || ':' || success::text
                   FROM public._sqlx_migrations ORDER BY version";
        sqlx::query_scalar::<_, String>(sql)
            .fetch_all(&self.target)
            .await
            .unwrap()
            .into_iter()
            .map(|row| {
                assert!(row.ends_with(":true"));
                row + "\n"
            })
            .collect()
    }
}

fn fixture_port() -> u16 {
    std::env::var("CHECKLIST_MIGRATION_TEST_PORT")
        .unwrap()
        .parse()
        .unwrap()
}

async fn disposable_target(port: u16) -> PgPool {
    let host = format!("127.0.0.1:{port}");
    let admin = PgPool::connect(&format!(
        "postgresql://checklist_ops_harness@{host}/checklist_ops_harness"
    ))
    .await
    .unwrap();
    sqlx::query("CREATE DATABASE checklist_ops_fix1")
        .execute(&admin)
        .await
        .unwrap();
    let target = PgPool::connect(&format!(
        "postgresql://checklist_ops_harness@{host}/checklist_ops_fix1"
    ))
    .await
    .unwrap();
    sqlx::raw_sql(
        "CREATE ROLE ops_migration LOGIN;
         CREATE ROLE ops_runtime LOGIN;
         REVOKE ALL ON DATABASE checklist_ops_fix1 FROM PUBLIC;
         REVOKE CREATE ON SCHEMA public FROM PUBLIC;
         GRANT CONNECT, CREATE ON DATABASE checklist_ops_fix1 TO ops_migration;
         GRANT CREATE ON SCHEMA public TO ops_migration;
         GRANT CONNECT ON DATABASE checklist_ops_fix1 TO ops_runtime;",
    )
    .execute(&target)
    .await
    .unwrap();
    target
}

fn write_fixture_url(path: &Path, port: u16, role: &str) {
    // The loopback fixture uses trust. This placeholder is only for URL validation.
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .unwrap();
    writeln!(
        file,
        "postgresql://{role}:unused@127.0.0.1:{port}/checklist_ops_fix1"
    )
    .unwrap();
}

fn assert_refused(result: Output, error: &str) {
    assert!(!result.status.success());
    assert!(result.stdout.is_empty());
    assert!(String::from_utf8_lossy(&result.stderr).contains(error));
}
