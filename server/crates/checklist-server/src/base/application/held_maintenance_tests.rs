//! CL-886: a maintenance turn may take as long as it likes. Queued jobs start, running jobs
//! renew and keep their leases, and the primary guard is checked, as if it did not run.

use super::*;
use checklist_store_core::{InitialMode, initialize, migrate};
use std::{fs::OpenOptions, io::Write, os::unix::fs::OpenOptionsExt};
use tokio::time::{Instant, sleep};

/// The key of the primary guard in `startup.rs`.
const PRIMARY_LOCK: i64 = 0x434c_3349_4130;
const PROJECT: &str = "held-project";
const IDENTITY: Identity = Identity {
    server_id: Uuid::from_u128(0x0b89_7c58_1412),
    incarnation: Uuid::from_u128(0xd454_c1ac_fb98),
};
/// Far below the length of the held turn, and long enough for a busy computer.
const SOON: Duration = Duration::from_secs(5);
/// One check every 5 s, one check of at most 3 s, and some slack.
const CHECKED: Duration = Duration::from_secs(10);

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[sqlx::test(migrations = false)]
#[ignore = "requires disposable PostgreSQL"]
async fn a_held_maintenance_turn_keeps_neither_jobs_nor_the_primary_check_waiting(pool: PgPool) {
    seed(&pool).await;
    let (_stop, shutdown) = watch::channel(false);
    let (_temp, config) = settings(&pool);
    let application = Application::open(
        &config,
        &pool,
        &Authority::from_static("127.0.0.1:8080"),
        shutdown,
    )
    .await
    .unwrap()
    .expect("the application has its keys");
    application.store.prepare_event_window().await.unwrap();
    until("a held turn", SOON * 2, async || held(&pool).await).await;

    let renewals = run_renewing_operation(&pool).await;
    let mut slowest = Duration::ZERO;
    for number in 0..6 {
        slowest = slowest.max(run_job(&pool, number).await);
        let age = guard_age(&pool).await;
        assert!(age < CHECKED, "the primary was last checked {age:?} ago");
        sleep(Duration::from_secs(2)).await;
    }
    assert!(held(&pool).await, "the turn ended before the last job");
    println!(
        "slowest of 6 jobs during a held turn: {slowest:?}; active job renewals: {renewals:?}"
    );

    sqlx::query("SELECT pg_terminate_backend(pid) FROM pg_locks WHERE locktype='advisory' AND (classid::bigint<<32|objid::bigint)=$1 AND database=(SELECT oid FROM pg_database WHERE datname=current_database())")
        .bind(PRIMARY_LOCK)
        .execute(&pool)
        .await
        .unwrap();
    until("a fenced store", CHECKED, async || {
        application.store.public_authority_epoch().await.is_err()
    })
    .await;
    assert!(
        held(&pool).await,
        "the turn ended before the lost primary was seen"
    );
}

async fn until(what: &str, limit: Duration, ready: impl AsyncFn() -> bool) {
    let end = Instant::now() + limit;
    while !ready().await {
        assert!(Instant::now() < end, "no {what} within {limit:?}");
        sleep(Duration::from_millis(50)).await;
    }
}

/// Queue one job for a lane that does next to nothing, and wait until it has ended.
async fn run_job(pool: &PgPool, number: i32) -> Duration {
    let queued = Instant::now();
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO checklist.worker_jobs(id,kind,dedupe_key,project_id,target_id,state,available_at)
         VALUES ($1,'closed_evidence',$1::text,$2,'no-ticket-'||$3::int,'ready',clock_timestamp())",
    )
    .bind(id)
    .bind(PROJECT)
    .bind(number)
    .execute(pool)
    .await
    .unwrap();
    until("finished job", SOON, async || {
        let (state, attempts): (String, i32) =
            sqlx::query_as("SELECT state,attempt_count FROM checklist.worker_jobs WHERE id=$1")
                .bind(id)
                .fetch_one(pool)
                .await
                .unwrap();
        assert!(attempts <= 1, "the job lost its lease");
        state == "complete"
    })
    .await;
    queued.elapsed()
}

/// Queue an active `media_intake_preview` operation whose run pauses 1.5 s before its second
/// `renew_job`, proving that running jobs renew and keep their lease while maintenance is held.
async fn run_renewing_operation(pool: &PgPool) -> (i64, f64) {
    let (op_id, job_id) = enqueue_preview_operation(pool).await;
    until("renewed operation", SOON * 2, async || {
        let (op_state, job_state, attempts, epoch, job_err, op_err): (
            String,
            String,
            i32,
            i64,
            Option<String>,
            Option<String>,
        ) = sqlx::query_as(
            "SELECT o.state,j.state,j.attempt_count,j.lease_epoch,j.last_error_code,
                    COALESCE(c.outcome_code,o.interruption_code)
             FROM checklist.operations o
             JOIN checklist.worker_jobs j ON j.id=$2
             LEFT JOIN checklist.commands c ON (c.principal,c.command_id)=(o.principal,o.error_command_id)
             WHERE o.id=$1",
        )
        .bind(op_id)
        .bind(job_id)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_ne!(
            op_state, "failed",
            "active operation failed: job_state={job_state} job_err={job_err:?} op_err={op_err:?}"
        );
        assert!(
            attempts <= 1 && epoch <= 1,
            "active job lost its lease or was reclaimed: job_err={job_err:?}"
        );
        op_state == "succeeded" && job_state == "complete"
    })
    .await;
    let (count, advanced_s, max_epoch, max_attempts): (i64, f64, i64, i32) = sqlx::query_as(
        "SELECT count(*),
                COALESCE(EXTRACT(EPOCH FROM max(new_until)-min(old_until))::float8, 0),
                COALESCE(max(lease_epoch), 0),
                COALESCE(max(attempt_count), 0)
         FROM checklist.held_lease_renewals WHERE job_id=$1",
    )
    .bind(job_id)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(count >= 2, "expected >=2 lease renewals, got {count}");
    assert!(
        advanced_s >= 1.0,
        "expected lease_until to advance >=1s across active work, got {advanced_s:.3}s"
    );
    assert_eq!((max_epoch, max_attempts), (1, 1), "lease was reclaimed");
    (count, advanced_s)
}

async fn enqueue_preview_operation(pool: &PgPool) -> (Uuid, Uuid) {
    let (op_id, cmd_id, proof_id, job_id) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    insert_preview_command(pool, cmd_id, proof_id).await;
    insert_preview_operation(pool, op_id, cmd_id, proof_id, job_id).await;
    (op_id, job_id)
}

async fn insert_preview_command(pool: &PgPool, cmd_id: Uuid, proof_id: Uuid) {
    sqlx::query(
        "INSERT INTO checklist.owner_proofs(challenge_id,device_id,device_generation,principal,
            command_id,action,project_id,incarnation,payload_digest,key_fingerprint,signature,
            signed_envelope,admitted_at)
         VALUES ($1,'held-owner',1,'held-owner-principal',$2,'media_intake_preview',$3,$4,
            sha256('held'::bytea),sha256('held'::bytea),sha256('a'::bytea)||sha256('b'::bytea),
            '{}'::jsonb,clock_timestamp())",
    )
    .bind(proof_id)
    .bind(cmd_id)
    .bind(PROJECT)
    .bind(IDENTITY.incarnation)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.commands(principal,command_id,project_id,method,digest,incarnation,admitted_at,state)
         VALUES ('held-owner-principal',$1,$2,'media_intake_preview',sha256('held'::bytea),$3,clock_timestamp(),'accepted')",
    )
    .bind(cmd_id.to_string()).bind(PROJECT).bind(IDENTITY.incarnation)
    .execute(pool).await.unwrap();
}

async fn insert_preview_operation(
    pool: &PgPool,
    op_id: Uuid,
    cmd_id: Uuid,
    proof_id: Uuid,
    job_id: Uuid,
) {
    let intent = serde_json::json!({
        "args": {"round_id": "held-round", "text": "active job while maintenance sleeps"},
        "owner_proof_id": proof_id,
    });
    let authority = serde_json::json!({
        "identity": {"issuer": "held-owner", "kind": "owner_device", "generation": 1, "authority_epoch": 1},
        "removes_content": false,
        "proofless_readmit": false,
    });
    sqlx::query(
        "INSERT INTO checklist.operations(id,principal,command_id,project_id,method,revision,
            grant_generation,incarnation,intent_digest,state,removal_scope,captured_removal_epoch,
            intent,created_at)
         VALUES ($1,'held-owner-principal',$2,$3,'media_intake_preview',1,1,$4,
            sha256('held'::bytea),'queued','project',0,$5,clock_timestamp())",
    )
    .bind(op_id)
    .bind(cmd_id.to_string())
    .bind(PROJECT)
    .bind(IDENTITY.incarnation)
    .bind(intent)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.internal_receipts(id,project_id,family,revision,subject_id,created_at,details)
         VALUES ($1,$2,'operation_authority',1,$3,clock_timestamp(),$4)",
    )
    .bind(format!("operation-authority:{op_id}")).bind(PROJECT).bind(op_id.to_string()).bind(authority)
    .execute(pool).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.worker_jobs(id,kind,dedupe_key,project_id,target_id,state,available_at)
         VALUES ($1,'operation',$2,$3,$2,'ready',clock_timestamp())",
    )
    .bind(job_id).bind(op_id.to_string()).bind(PROJECT)
    .execute(pool).await.unwrap();
    sqlx::query("SELECT pg_notify('checklist_jobs', '')")
        .execute(pool)
        .await
        .unwrap();
}

/// Whether a statement of the clean-up sleeps now.
async fn held(pool: &PgPool) -> bool {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM pg_stat_activity
          WHERE datname=current_database() AND wait_event='PgSleep'
            AND query NOT LIKE 'UPDATE checklist.operations%')",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

/// How long ago the connection that holds the primary guard began its last statement.
async fn guard_age(pool: &PgPool) -> Duration {
    let seconds: f64 = sqlx::query_scalar(
        "SELECT EXTRACT(EPOCH FROM clock_timestamp()-a.query_start)::float8
           FROM pg_locks l JOIN pg_stat_activity a USING(pid)
          WHERE l.locktype='advisory' AND (l.classid::bigint<<32|l.objid::bigint)=$1
            AND a.datname=current_database()",
    )
    .bind(PRIMARY_LOCK)
    .fetch_one(pool)
    .await
    .unwrap();
    Duration::from_secs_f64(seconds)
}

/// A due ticket whose receipt match sleeps for a second at every 1,500th receipt: at most four
/// times in a page of 5,000, below the statement timeout, and about 40 s for the whole store.
async fn seed(pool: &PgPool) {
    migrate(pool, checklist_store_migrations::migrator())
        .await
        .unwrap();
    initialize(pool, IDENTITY, InitialMode::Writable)
        .await
        .unwrap();
    sqlx::raw_sql(include_str!("held_maintenance_tests.sql"))
        .execute(pool)
        .await
        .unwrap();
}

fn settings(pool: &PgPool) -> (TempDir, Settings) {
    let folder = std::env::temp_dir().join(format!("held-maintenance-{}", Uuid::new_v4()));
    std::fs::create_dir(&folder).unwrap();
    let guard = TempDir(folder.clone());
    let secret = |name: &str, value: &str| {
        let path = folder.join(name);
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .unwrap()
            .write_all(value.as_bytes())
            .unwrap();
        path
    };
    let options = pool.connect_options();
    let url = format!(
        "postgresql://postgres:fixture@127.0.0.1:{}/{}",
        options.get_port(),
        options.get_database().unwrap()
    );
    let key = |letter: &str| letter.repeat(42) + "A";
    let config = serde_json::from_value(serde_json::json!({
        "database_url_file": secret("database-url", &url),
        "s3_endpoint": "http://objects.invalid:9000",
        "server_id": IDENTITY.server_id,
        "store_incarnation": IDENTITY.incarnation,
        "identity_key_file": secret("identity-key", &key("a")),
        "admission_key_file": secret("admission-key", &key("b")),
        "cursor_key_file": secret("cursor-key", &key("c")),
    }))
    .unwrap();
    (guard, config)
}
