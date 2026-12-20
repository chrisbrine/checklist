use super::{CaptureFiles, Captures, ExactStorage, Res, SnapshotWriter, release_effect};
use crate::cleanup::exclusive_effect;
use serde_json::{Value, json};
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
    time::Duration,
};
use tokio::io::{AsyncWrite, AsyncWriteExt};
use uuid::Uuid;

const MINIMAL_SCHEMA: &str = "\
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

pub(super) struct CallsiteFixture {
    control_dsn: String,
    db_name: String,
    dir: PathBuf,
    pub(super) pool_a: PgPool,
    pub(super) pool_b: PgPool,
    pub(super) conn_b: PoolConnection<Postgres>,
    pub(super) captures: Captures,
    pub(super) bucket: String,
}

impl CallsiteFixture {
    pub(super) async fn open() -> Option<Self> {
        let Ok(dsn) = std::env::var("CHECKLIST_TEST_DATABASE_URL") else {
            eprintln!("capture callsite test skipped: CHECKLIST_TEST_DATABASE_URL unset");
            return None;
        };
        let incarnation = Uuid::new_v4();
        let (db_name, pool_a, pool_b) = create_minimal_db(&dsn, incarnation).await;
        let (dir, captures, bucket) = build_captures(&pool_a, incarnation);
        let conn_b = pool_b.acquire().await.unwrap();
        Some(Self {
            control_dsn: dsn,
            db_name,
            dir,
            pool_a,
            pool_b,
            conn_b,
            captures,
            bucket,
        })
    }

    pub(super) fn files(&self, name: &str) -> (PathBuf, PathBuf) {
        let sub = self.dir.join(name);
        std::fs::DirBuilder::new().mode(0o700).create(&sub).unwrap();
        (sub.join("database.pg"), sub.join("manifest.json"))
    }

    pub(super) fn capture_files<'a>(&self, paths: &'a (PathBuf, PathBuf)) -> CaptureFiles<'a> {
        let (database, manifest) = (&paths.0, &paths.1);
        CaptureFiles { database, manifest }
    }

    pub(super) async fn seed_draining(&self, op: Uuid) {
        let id = op.to_string();
        for sql in [
            "INSERT INTO checklist.backup_generations(id,revision,state,storage_format,created_at)
             VALUES($1,1,'capturing','incremental_v2',clock_timestamp())",
            "INSERT INTO checklist.backup_capture_barriers(backup_id,state) VALUES($1,'draining')",
        ] {
            sqlx::query(sql)
                .bind(&id)
                .execute(&self.pool_a)
                .await
                .unwrap();
        }
    }

    pub(super) fn retire_intent(&self, gen_id: Uuid, intent_id: Uuid, manifest_id: Uuid) -> Value {
        json!({
            "intent_id": intent_id,
            "manifest": {
                "object_id": manifest_id,
                "bucket": self.bucket,
                "key": format!("system/backups/{gen_id}/manifest/{manifest_id}"),
                "object_revision": 1,
                "provider_version": null,
                "size": 16,
                "sha256": "00".repeat(32),
            }
        })
    }

    pub(super) async fn seed_retiring(
        &self,
        gen_id: Uuid,
        manifest_id: Uuid,
        intent: &Value,
        complete_receipt: Option<Uuid>,
    ) {
        let key = format!("system/backups/{gen_id}/manifest/{manifest_id}");
        sqlx::query(
            "INSERT INTO checklist.objects(id,revision,bucket,bucket_role,object_key,size,sha256,state)
             VALUES($1,1,$2,'operator_recovery',$3,16,$4,'available')",
        )
        .bind(manifest_id).bind(&self.bucket).bind(&key).bind(&[0u8; 32][..])
        .execute(&self.pool_a).await.unwrap();
        sqlx::query(
            "INSERT INTO checklist.backup_generations(id,revision,state,storage_format,manifest_object,retirement)
             VALUES($1,1,'retiring','incremental_v2',$2,$3)",
        )
        .bind(gen_id.to_string()).bind(manifest_id).bind(intent)
        .execute(&self.pool_a).await.unwrap();
        if let Some(intent_id) = complete_receipt {
            sqlx::query(
                "INSERT INTO checklist.internal_receipts(id,family,revision,subject_id,state,created_at,details)
                 VALUES($1,'backup_trash',1,$2,'complete',clock_timestamp(),jsonb_build_object('next',2,'object_count',0))",
            )
            .bind(format!("backup-trash:{intent_id}")).bind(gen_id.to_string())
            .execute(&self.pool_a).await.unwrap();
        }
    }

    pub(super) async fn assert_unlocked_now(&mut self, id: Uuid, check_local: bool, label: &str) {
        if check_local {
            assert!(
                self.captures.materializing.try_lock().is_ok(),
                "{label}: local preseal mutex must be released before return"
            );
        }
        let lock = PgAdvisoryLock::new(format!("checklist.retention.effect:{id}"));
        let guard = lock
            .try_acquire(&mut *self.conn_b)
            .await
            .unwrap()
            .left()
            .unwrap_or_else(|| {
                panic!("{label}: advisory lock still held on immediate direct probe")
            });
        guard.release_now().await.unwrap();
        let retry = exclusive_effect(&self.pool_b, id)
            .await
            .unwrap_or_else(|e| panic!("{label}: immediate pool_b retry hit {e:?}"));
        release_effect(retry).await;
    }

    pub(super) async fn cleanup(self) {
        drop(self.conn_b);
        drop(self.captures);
        self.pool_a.close().await;
        self.pool_b.close().await;
        let opts = PgConnectOptions::from_str(&self.control_dsn).unwrap();
        let control = PgPoolOptions::new().connect_with(opts).await.unwrap();
        let sql = format!("DROP DATABASE IF EXISTS {}", self.db_name);
        let _ = sqlx::query(sqlx::AssertSqlSafe(sql))
            .execute(&control)
            .await;
        control.close().await;
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn create_minimal_db(dsn: &str, incarnation: Uuid) -> (String, PgPool, PgPool) {
    let base = PgConnectOptions::from_str(dsn).expect("valid disposable PG URL");
    assert_eq!(base.get_host(), "127.0.0.1");
    let db_name = format!("cl789_{}", Uuid::new_v4().simple());
    let admin = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(base.clone())
        .await
        .unwrap();
    let ddl = format!("CREATE DATABASE {db_name}");
    sqlx::query(sqlx::AssertSqlSafe(ddl))
        .execute(&admin)
        .await
        .unwrap();
    admin.close().await;
    let target = base.database(&db_name);
    let open = || PgPoolOptions::new().min_connections(1).max_connections(3);
    let pool_a = open().connect_with(target.clone()).await.unwrap();
    let pool_b = open().connect_with(target).await.unwrap();
    let schema = format!(
        "{MINIMAL_SCHEMA}INSERT INTO checklist.installation(singleton,incarnation,admission_mode,event_head) VALUES(TRUE,'{incarnation}','writable',1);"
    );
    sqlx::raw_sql(sqlx::AssertSqlSafe(schema))
        .execute(&pool_a)
        .await
        .unwrap();
    (db_name, pool_a, pool_b)
}

fn build_captures(pool: &PgPool, incarnation: Uuid) -> (PathBuf, Captures, String) {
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

fn runtime_age_identity() -> String {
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
