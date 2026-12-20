pub(super) use super::callsite_schema::{OkDump, SlowDump, database_exists};
use super::{
    CaptureFiles, Captures,
    callsite_schema::{MINIMAL_SCHEMA, ReleaseProbe, build_captures, close_and_drop},
    release_effect,
};
use crate::cleanup::exclusive_effect;
use serde_json::{Value, json};
use sqlx::{
    PgPool, Postgres,
    pool::PoolConnection,
    postgres::{PgAdvisoryLock, PgConnectOptions, PgPoolOptions},
};
use std::{os::unix::fs::DirBuilderExt, path::PathBuf, str::FromStr};
use uuid::Uuid;

pub(super) struct CallsiteFixture {
    control_dsn: String,
    db_name: String,
    dir: PathBuf,
    pool_a: Option<PgPool>,
    pool_b: Option<PgPool>,
    conn_b: Option<PoolConnection<Postgres>>,
    captures: Option<Captures>,
    probe: Option<ReleaseProbe>,
    bucket: String,
    cleaned: bool,
}

impl CallsiteFixture {
    pub(super) async fn open() -> Option<Self> {
        let Ok(dsn) = std::env::var("CHECKLIST_TEST_DATABASE_URL") else {
            eprintln!("capture callsite test skipped: CHECKLIST_TEST_DATABASE_URL unset");
            return None;
        };
        let incarnation = Uuid::new_v4();
        let (db_name, pool_a, pool_b, probe) = create_minimal_db(&dsn, incarnation).await;
        let (dir, captures, bucket) = build_captures(&pool_a, incarnation);
        let conn_b = pool_b.acquire().await.unwrap();
        Some(Self {
            control_dsn: dsn,
            db_name,
            dir,
            pool_a: Some(pool_a),
            pool_b: Some(pool_b),
            conn_b: Some(conn_b),
            captures: Some(captures),
            probe: Some(probe),
            bucket,
            cleaned: false,
        })
    }

    pub(super) fn captures(&self) -> &Captures {
        self.captures.as_ref().unwrap()
    }

    pub(super) fn pool_b(&self) -> &PgPool {
        self.pool_b.as_ref().unwrap()
    }

    pub(super) fn probe(&self) -> &ReleaseProbe {
        self.probe.as_ref().unwrap()
    }

    pub(super) fn cleanup_probe(&self) -> (String, String, PathBuf) {
        (
            self.control_dsn.clone(),
            self.db_name.clone(),
            self.dir.clone(),
        )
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
        let (id, pool) = (op.to_string(), self.pool_a.as_ref().unwrap());
        for sql in [
            "INSERT INTO checklist.backup_generations(id,revision,state,storage_format,created_at)
             VALUES($1,1,'capturing','incremental_v2',clock_timestamp())",
            "INSERT INTO checklist.backup_capture_barriers(backup_id,state) VALUES($1,'draining')",
        ] {
            sqlx::query(sql).bind(&id).execute(pool).await.unwrap();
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
        let pool = self.pool_a.as_ref().unwrap();
        let key = format!("system/backups/{gen_id}/manifest/{manifest_id}");
        sqlx::query(
            "INSERT INTO checklist.objects(id,revision,bucket,bucket_role,object_key,size,sha256,state)
             VALUES($1,1,$2,'operator_recovery',$3,16,$4,'available')",
        )
        .bind(manifest_id)
        .bind(&self.bucket)
        .bind(&key)
        .bind(&[0u8; 32][..])
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO checklist.backup_generations(id,revision,state,storage_format,manifest_object,retirement)
             VALUES($1,1,'retiring','incremental_v2',$2,$3)",
        )
        .bind(gen_id.to_string())
        .bind(manifest_id)
        .bind(intent)
        .execute(pool)
        .await
        .unwrap();
        if let Some(intent_id) = complete_receipt {
            sqlx::query(
                "INSERT INTO checklist.internal_receipts(id,family,revision,subject_id,state,created_at,details)
                 VALUES($1,'backup_trash',1,$2,'complete',clock_timestamp(),jsonb_build_object('next',2,'object_count',0))",
            )
            .bind(format!("backup-trash:{intent_id}"))
            .bind(gen_id.to_string())
            .execute(pool)
            .await
            .unwrap();
        }
    }

    pub(super) async fn assert_unlocked_now(&mut self, id: Uuid, check_local: bool, label: &str) {
        if check_local {
            assert!(
                self.captures().materializing.try_lock().is_ok(),
                "{label}: local preseal mutex must be released before return"
            );
        }
        let lock = PgAdvisoryLock::new(format!("checklist.retention.effect:{id}"));
        let conn = self.conn_b.as_mut().unwrap();
        let guard = lock
            .try_acquire(&mut **conn)
            .await
            .unwrap()
            .left()
            .unwrap_or_else(|| {
                panic!("{label}: advisory lock still held on immediate direct probe")
            });
        guard.release_now().await.unwrap();
        let retry = exclusive_effect(self.pool_b(), id)
            .await
            .unwrap_or_else(|e| panic!("{label}: immediate pool_b retry hit {e:?}"));
        release_effect(retry).await;
    }

    pub(super) async fn cleanup(mut self) {
        self.cleaned = true;
        self.captures.take();
        self.probe.take();
        close_and_drop(
            self.conn_b.take(),
            self.pool_a.take(),
            self.pool_b.take(),
            &self.control_dsn,
            &self.db_name,
        )
        .await;
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Drop for CallsiteFixture {
    fn drop(&mut self) {
        if self.cleaned {
            return;
        }
        self.captures.take();
        self.probe.take();
        let (conn_b, pool_a, pool_b) = (self.conn_b.take(), self.pool_a.take(), self.pool_b.take());
        let (dsn, db_name, dir) = (
            self.control_dsn.clone(),
            self.db_name.clone(),
            self.dir.clone(),
        );
        let _ = std::thread::spawn(move || {
            cleanup_on_thread(conn_b, pool_a, pool_b, &dsn, &db_name, &dir);
        })
        .join();
    }
}

fn cleanup_on_thread(
    conn_b: Option<PoolConnection<Postgres>>,
    pool_a: Option<PgPool>,
    pool_b: Option<PgPool>,
    dsn: &str,
    db_name: &str,
    dir: &std::path::Path,
) {
    if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        rt.block_on(close_and_drop(conn_b, pool_a, pool_b, dsn, db_name));
    }
    let _ = std::fs::remove_dir_all(dir);
}

async fn create_minimal_db(dsn: &str, incarnation: Uuid) -> (String, PgPool, PgPool, ReleaseProbe) {
    let base = PgConnectOptions::from_str(dsn).expect("valid disposable PG URL");
    assert_eq!(base.get_host(), "127.0.0.1");
    let db_name = format!("identity_capture_{}", Uuid::new_v4().simple());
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
    let mut setup = sqlx::ConnectOptions::connect(&target).await.unwrap();
    let schema = format!(
        "{MINIMAL_SCHEMA}INSERT INTO checklist.installation(singleton,incarnation,admission_mode,event_head) VALUES(TRUE,'{incarnation}','writable',1);"
    );
    sqlx::raw_sql(sqlx::AssertSqlSafe(schema))
        .execute(&mut setup)
        .await
        .unwrap();
    sqlx::Connection::close(setup).await.unwrap();
    let pool_b = PgPoolOptions::new()
        .min_connections(0)
        .max_connections(4)
        .connect_with(target.clone())
        .await
        .unwrap();
    let probe = ReleaseProbe::new(pool_b.clone());
    let pool_a = probe.connect_probed(target, 3).await;
    (db_name, pool_a, pool_b, probe)
}
