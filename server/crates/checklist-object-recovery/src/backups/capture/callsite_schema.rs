use super::{Captures, ExactStorage, Res, SnapshotWriter};
use sqlx::{
    PgPool, Postgres,
    pool::PoolConnection,
    postgres::{PgAdvisoryLock, PgConnectOptions, PgPoolOptions},
};
use std::{
    fs::OpenOptions,
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::PathBuf,
    str::FromStr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncWrite, AsyncWriteExt},
    sync::Notify,
};
use uuid::Uuid;

pub(super) struct OkDump;

impl SnapshotWriter for OkDump {
    async fn write(
        &self,
        _snapshot: &str,
        output: &mut (impl AsyncWrite + Unpin + Send),
    ) -> Res<()> {
        output.write_all(b"PGDMP-cl789-dump").await.unwrap();
        Ok(())
    }
}

pub(super) struct SlowDump(pub(super) Duration);

impl SnapshotWriter for SlowDump {
    async fn write(
        &self,
        _snapshot: &str,
        _output: &mut (impl AsyncWrite + Unpin + Send),
    ) -> Res<()> {
        tokio::time::sleep(self.0).await;
        Ok(())
    }
}

pub(super) async fn database_exists(control_dsn: &str, db_name: &str) -> bool {
    let opts = PgConnectOptions::from_str(control_dsn).unwrap();
    let control = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await
        .unwrap();
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_database WHERE datname = $1)")
            .bind(db_name)
            .fetch_one(&control)
            .await
            .unwrap();
    control.close().await;
    exists
}

pub(super) async fn close_and_drop(
    conn_b: Option<PoolConnection<Postgres>>,
    pool_a: Option<PgPool>,
    pool_b: Option<PgPool>,
    control_dsn: &str,
    db_name: &str,
) {
    if let Some(conn) = conn_b {
        drop(conn.detach());
    }
    for pool in [pool_a, pool_b].into_iter().flatten() {
        while let Some(conn) = pool.try_acquire() {
            drop(conn.detach());
        }
        drop(pool);
    }
    let Ok(opts) = PgConnectOptions::from_str(control_dsn) else {
        return;
    };
    let Ok(control) = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(opts)
        .await
    else {
        return;
    };
    drop_database_clean(&control, db_name).await;
    control.close().await;
}

async fn drop_database_clean(control: &PgPool, db_name: &str) {
    let sql = format!("DROP DATABASE IF EXISTS {db_name}");
    if sqlx::query(sqlx::AssertSqlSafe(sql.clone()))
        .execute(control)
        .await
        .is_ok()
    {
        return;
    }
    let _ = sqlx::query(
        "SELECT pg_terminate_backend(pid) FROM pg_stat_activity
         WHERE datname = $1 AND pid <> pg_backend_pid()",
    )
    .bind(db_name)
    .execute(control)
    .await;
    for _ in 0..10 {
        if sqlx::query(sqlx::AssertSqlSafe(sql.clone()))
            .execute(control)
            .await
            .is_ok()
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

pub(super) fn build_captures(pool: &PgPool, incarnation: Uuid) -> (PathBuf, Captures, String) {
    let dir = std::env::temp_dir().join(format!("checklist-cl789-{}", Uuid::new_v4().simple()));
    let root_dir = dir.join("root");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&root_dir)
        .unwrap();
    let key_file = dir.join("age.key");
    let identity = runtime_age_identity();
    OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&key_file)
        .unwrap()
        .write_all(identity.as_bytes())
        .unwrap();
    let recovery = ExactStorage::backup_root_with_identity(&root_dir, &key_file).unwrap();
    let bucket = recovery.bucket().to_owned();
    let managed =
        ExactStorage::connect("http://127.0.0.1:1", "us-east-1", "k", "s", None, "managed")
            .unwrap();
    let captures = Captures::new(pool.clone(), incarnation, managed, recovery).unwrap();
    (dir, captures, bucket)
}

pub(super) const MINIMAL_SCHEMA: &str = "\
CREATE SCHEMA checklist;
CREATE DOMAIN checklist.entity_id AS TEXT;
CREATE FUNCTION checklist.lock_object_retention() RETURNS void LANGUAGE sql AS $$ SELECT NULL::void $$;
CREATE FUNCTION checklist.lock_backup_records() RETURNS void LANGUAGE sql AS $$ SELECT NULL::void $$;
CREATE TABLE checklist.installation (singleton BOOLEAN PRIMARY KEY, incarnation UUID NOT NULL, admission_mode TEXT NOT NULL, event_head BIGINT NOT NULL);
CREATE TABLE checklist.promotion_boundary (promoted_at TIMESTAMPTZ);
CREATE TABLE checklist.projects (id TEXT PRIMARY KEY);
CREATE TABLE checklist.object_removal_intents (state TEXT, release_verified_at TIMESTAMPTZ, released_at TIMESTAMPTZ);
CREATE TABLE checklist.objects (id UUID PRIMARY KEY, object_series_id UUID, kind TEXT, revision BIGINT NOT NULL, object_version BIGINT, bucket TEXT NOT NULL, bucket_role TEXT NOT NULL, object_key TEXT NOT NULL, display_name TEXT, size BIGINT NOT NULL, sha256 BYTEA NOT NULL, state TEXT NOT NULL, provider_version TEXT, trash_key TEXT, trash_provider_version TEXT, created_at TIMESTAMPTZ, updated_at TIMESTAMPTZ);
CREATE TABLE checklist.backup_generations (id TEXT PRIMARY KEY, revision INT NOT NULL, state TEXT NOT NULL, storage_format TEXT, created_at TIMESTAMPTZ, parent_backup_id TEXT, end_lsn TEXT, base_backup_name TEXT, verified_at TIMESTAMPTZ, cleanup_proof_order BIGINT, manifest_object UUID, manifest_sha256 BYTEA, object_count BIGINT, retirement JSONB, pinned BOOLEAN NOT NULL DEFAULT FALSE, upgrade_protection TEXT);
CREATE TABLE checklist.backup_capture_barriers (backup_id TEXT PRIMARY KEY, state TEXT NOT NULL, source_head BIGINT, source_snapshot_digest BYTEA, database_part UUID, manifest_part UUID, database_dispatch_at TIMESTAMPTZ, manifest_dispatch_at TIMESTAMPTZ, capture_metadata JSONB);
CREATE TABLE checklist.backup_capture_locators (backup_id checklist.entity_id NOT NULL, object_id UUID NOT NULL, size BIGINT, sha256 BYTEA, locator JSONB, dispatch_at TIMESTAMPTZ, released_at TIMESTAMPTZ, PRIMARY KEY (backup_id, object_id));
CREATE TABLE checklist.backup_generation_deltas (backup_id checklist.entity_id NOT NULL, object_id UUID NOT NULL, change TEXT NOT NULL, sha256 BYTEA, size BIGINT, locator TEXT, source_locator JSONB, verified_at TIMESTAMPTZ, PRIMARY KEY (backup_id, object_id));
CREATE TABLE checklist.backup_objects (backup_id checklist.entity_id NOT NULL, object_id UUID NOT NULL, sha256 BYTEA, size BIGINT, locator TEXT, verified_at TIMESTAMPTZ, PRIMARY KEY (backup_id, object_id));
CREATE TABLE checklist.backup_sealed_objects (object_id UUID NOT NULL, sha256 BYTEA NOT NULL, size BIGINT NOT NULL, locator TEXT NOT NULL, source_locator JSONB, first_proof_order BIGINT, removed_before_proof_order BIGINT, retiring_by_backup_id TEXT, PRIMARY KEY (object_id, sha256));
CREATE TABLE checklist.internal_receipts (id TEXT PRIMARY KEY, family TEXT NOT NULL, revision INT NOT NULL, subject_id TEXT NOT NULL, state TEXT NOT NULL, created_at TIMESTAMPTZ NOT NULL, details JSONB NOT NULL);
CREATE TABLE checklist.backup_object_pins (backup_id TEXT NOT NULL, released_at TIMESTAMPTZ);
CREATE TABLE checklist.storage_holds (owner_reference_id TEXT NOT NULL, kind TEXT NOT NULL, state TEXT NOT NULL);
";

/// Observes whether a PG advisory lock was already unlocked BEFORE `sqlx`'s
/// `PoolConnection::return_to_pool` flushes queued Drop-time queries via `ping()`.
#[derive(Clone)]
pub(super) struct ReleaseProbe {
    target: Arc<Mutex<Option<Uuid>>>,
    unlocked: Arc<AtomicBool>,
    returned: Arc<Notify>,
    probe_pool: PgPool,
}

impl ReleaseProbe {
    pub(super) fn new(probe_pool: PgPool) -> Self {
        Self {
            target: Arc::new(Mutex::new(None)),
            unlocked: Arc::new(AtomicBool::new(false)),
            returned: Arc::new(Notify::new()),
            probe_pool,
        }
    }

    pub(super) fn arm(&self, id: Uuid) {
        self.unlocked.store(false, Ordering::SeqCst);
        *self.target.lock().unwrap() = Some(id);
    }

    pub(super) fn disarm(&self) {
        *self.target.lock().unwrap() = None;
    }

    pub(super) async fn wait_returned(&self) -> bool {
        tokio::time::timeout(Duration::from_secs(3), self.returned.notified())
            .await
            .expect("timed out waiting for pool connection return");
        self.unlocked.load(Ordering::SeqCst)
    }

    pub(super) async fn connect_probed(&self, opts: PgConnectOptions, max: u32) -> PgPool {
        let probe = self.clone();
        PgPoolOptions::new()
            .min_connections(0)
            .max_connections(max)
            .after_release(move |_, _| Box::pin(probe.clone().observe_after_release()))
            .connect_with(opts)
            .await
            .unwrap()
    }

    async fn observe_after_release(self) -> Result<bool, sqlx::Error> {
        self.observe_return().await;
        Ok(true)
    }

    async fn observe_return(&self) {
        let Some(id) = self.target.lock().unwrap().take() else {
            return;
        };
        let mut conn = self.probe_pool.acquire().await.unwrap();
        let lock = PgAdvisoryLock::new(format!("checklist.retention.effect:{id}"));
        if let sqlx::Either::Left(guard) = lock.try_acquire(&mut *conn).await.unwrap() {
            let _ = guard.release_now().await;
            self.unlocked.store(true, Ordering::SeqCst);
        }
        self.returned.notify_one();
    }
}

pub(super) fn runtime_age_identity() -> String {
    let raw = [*Uuid::new_v4().as_bytes(), *Uuid::new_v4().as_bytes()];
    let mut words = Vec::with_capacity(58);
    let (mut acc, mut nbits) = (0u32, 0u8);
    for byte in raw.into_iter().flatten() {
        acc = (acc << 8) | u32::from(byte);
        nbits += 8;
        while nbits >= 5 {
            nbits -= 5;
            words.push(((acc >> nbits) & 31) as u8);
        }
    }
    words.push(((acc << (5 - nbits)) & 31) as u8);
    let hrp = "age-secret-key-";
    let chk = bech32_checksum(hrp.as_bytes(), &words);
    words.extend((0..6).rev().map(|i| ((chk >> (5 * i)) & 31) as u8));
    let alpha = b"qpzry9x8gf2tvdw0s3jn54khce6mua7l";
    let body: String = words.iter().map(|&w| alpha[w as usize] as char).collect();
    format!("{hrp}1{body}\n").to_ascii_uppercase()
}

fn bech32_checksum(hrp: &[u8], payload: &[u8]) -> u32 {
    const POLY: [u32; 5] = [0x3b6a57b2, 0x26508e6d, 0x1ea119fa, 0x3d4233dd, 0x2a1462b3];
    let mut c = 1u32;
    let hi_hrp = hrp.iter().map(|b| b >> 5);
    let lo_hrp = hrp.iter().map(|b| b & 31);
    for v in hi_hrp
        .chain([0])
        .chain(lo_hrp)
        .chain(payload.iter().copied())
        .chain([0; 6])
    {
        let hi = c >> 25;
        c = ((c & 0x01ff_ffff) << 5) ^ u32::from(v);
        c ^= (0..5).fold(0, |a, i| a ^ (POLY[i] * ((hi >> i) & 1)));
    }
    c ^ 1
}
