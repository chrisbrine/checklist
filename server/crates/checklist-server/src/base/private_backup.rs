use super::{
    application::startup::{key, pool_lane},
    dependencies,
    settings::{PEM_BYTES, Settings, read_file, read_secret},
};
use checklist_api_registry::registry::private_backup::{BackupLanes, BackupWorker, WorkerStorage};
use checklist_object_operations::backups::{
    DEFAULT_BACKUP_ROOT, ExactStorage, publish_recovery_ready,
};
use checklist_store_admission::proof::AdmissionKey;
use checklist_store_core::Identity;
use checklist_store_runtime::{
    Store,
    production::{LaneDriver, Outcome, Timing, Turn},
};
use std::{error::Error, ffi::OsStr, os::fd::OwnedFd, path::Path, time::Duration};

const PRIVATE_LOCK: i64 = 0x434c_3349_4230;
type Res<T> = Result<T, Box<dyn Error>>;

pub async fn run(root: Option<OwnedFd>) -> Res<()> {
    let settings = Settings::load()?;
    let (pool, id, store, recovery, descriptor_mode) = open_verified(&settings, root).await?;
    let mut guard = private_guard(&pool).await?;
    let listener = pool_lane(&pool, 1);
    let lanes = LaneDriver::spawn(BackupLanes::specs(), listener, Timing::PRODUCTION)
        .with_housekeeping(Duration::from_secs(5));
    let (mut worker, _scratch_owner) = build_worker(pool, id.incarnation, settings, recovery)?;
    serve_worker(&mut worker, &store, &mut guard, (descriptor_mode, lanes)).await
}

fn build_worker(
    pool: sqlx::PgPool,
    incarnation: uuid::Uuid,
    settings: Settings,
    recovery: ExactStorage,
) -> Res<(BackupWorker, std::fs::File)> {
    let storage = worker_storage(&settings, recovery)?;
    let program = settings
        .backup_pg_dump
        .ok_or("private worker requires an absolute pg_dump path")?;
    let service = settings
        .backup_pg_service_file
        .ok_or("private worker requires the libpq service file")?;
    let scratch = settings
        .work_dir
        .ok_or("private worker requires a stable private scratch directory")?;
    if !program.is_absolute() || !service.is_absolute() {
        return Err("private dump paths must be absolute".into());
    }
    // Keep the local owner lock across the process lifetime. A PostgreSQL
    // connection loss alone does not establish that the old writer stopped.
    let scratch_owner = lock_scratch(&scratch)?;
    let mut worker = BackupWorker::new(pool, incarnation, storage, program, service, scratch)?;
    if let Some(wal_state_dir) = settings.backup_wal_state_dir {
        if !wal_state_dir.is_absolute() {
            return Err("private WAL state directory must be absolute".into());
        }
        worker = worker.with_wal_state_dir(wal_state_dir);
    }
    Ok((worker, scratch_owner))
}

pub async fn seal_object_delta(request: &OsStr, root: Option<OwnedFd>) -> Res<()> {
    let request = checklist_object_delta::parse_request(request)?;
    let settings = Settings::load()?;
    let (pool, _, _, recovery, _) = open_verified(&settings, root).await?;
    let storage = worker_storage(&settings, recovery)?;
    checklist_object_delta::run(&request, &pool, &storage.managed, &storage.recovery).await
}

#[cfg(feature = "difftest-fixture")]
pub async fn seal_object_delta_for_fixture(
    pool: &sqlx::PgPool,
    id: Identity,
    managed: &ExactStorage,
    recovery: &ExactStorage,
    request: &checklist_object_delta::DeltaRequest,
) -> Res<serde_json::Value> {
    verify_primary(pool.clone(), id, &[0; 32]).await?;
    checklist_object_delta::seal_object_delta(pool, managed, recovery, request)
        .await
        .map_err(|error| format!("seal-object-delta failed ({})", error.code()).into())
}

async fn open_verified(
    settings: &Settings,
    root: Option<OwnedFd>,
) -> Res<(sqlx::PgPool, Identity, Store, ExactStorage, bool)> {
    let (recovery, descriptor_mode) = recovery_storage(settings, root)?;
    let id = pinned_identity(settings)?;
    let admission_key = key(&settings.admission_key_file)?;
    let pool = dependencies::database(settings).await?.as_ref().clone();
    let store = verify_primary(pool.clone(), id, &admission_key).await?;
    Ok((pool, id, store, recovery, descriptor_mode))
}

async fn verify_primary(pool: sqlx::PgPool, id: Identity, key: &[u8; 32]) -> Res<Store> {
    if id.server_id.is_nil() || id.incarnation.is_nil() {
        return Err("private worker requires pinned server identity".into());
    }
    let store = Store::for_verified_primary(pool, id, AdmissionKey::new(key));
    store.public_authority_epoch().await?;
    Ok(store)
}

async fn serve_worker(
    worker: &mut BackupWorker,
    store: &Store,
    guard: &mut sqlx::PgConnection,
    lanes: (bool, LaneDriver),
) -> Res<()> {
    let shutdown = super::shutdown_signal()?;
    tokio::pin!(shutdown);
    let worker_loop = worker_loop(worker, store, guard, lanes);
    tokio::select! {
        _result = worker_loop => _result?,
        () = &mut shutdown => (),
    }
    Ok(())
}

/// Housekeeping runs 5 s after an idle turn as before; job lanes wake on their own.
async fn worker_loop(
    worker: &mut BackupWorker,
    store: &Store,
    guard: &mut sqlx::PgConnection,
    (descriptor_mode, mut lanes): (bool, LaneDriver),
) -> Result<(), &'static str> {
    check_guard(guard).await?;
    if descriptor_mode {
        publish_recovery_ready()
            .await
            .map_err(|_| "private backup readiness could not be published")?;
    }
    loop {
        lanes.ready().await;
        match lanes.due_turn(store).await {
            Ok(Some(turn)) => private_turn(worker, store, &mut lanes, turn).await,
            Ok(None) => (),
            Err(e) => eprintln!("private worker horizon refused [{}]", e.code()),
        }
        check_guard(guard).await?;
    }
}

async fn private_turn(
    worker: &mut BackupWorker,
    store: &Store,
    lanes: &mut LaneDriver,
    turn: Turn,
) {
    let result = match &turn {
        Turn::All => worker.turn(store).await,
        Turn::Lanes(due) => worker.turn_lanes(store, BackupLanes::select(due)).await,
    };
    if let Err(e) = &result {
        eprintln!("private worker turn refused [{}]", e.code());
    }
    lanes.record_turn(&turn, Outcome::of(&result));
}

async fn check_guard(guard: &mut sqlx::PgConnection) -> Result<(), &'static str> {
    sqlx::query("SELECT 1")
        .execute(guard)
        .await
        .map_err(|_| "private backup guard disconnected")?;
    Ok(())
}

fn lock_scratch(scratch: &Path) -> Res<std::fs::File> {
    if !scratch.is_absolute()
        || !std::fs::symlink_metadata(scratch)
            .is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
    {
        return Err("private scratch directory is unavailable".into());
    }
    let path = scratch.join("worker.lock");
    if std::fs::symlink_metadata(&path).is_ok_and(|m| !m.file_type().is_file()) {
        return Err("private scratch lock path is not a regular file".into());
    }
    let mut options = std::fs::OpenOptions::new();
    options.create(true).truncate(false).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        if std::fs::symlink_metadata(scratch)?.permissions().mode() & 0o077 != 0 {
            return Err("private scratch directory permissions are too broad".into());
        }
        options.mode(0o600);
    }
    let lock = options
        .open(path)
        .map_err(|_| "private scratch lock could not be opened")?;
    lock.try_lock()
        .map_err(|_| "private scratch already has a worker")?;
    Ok(lock)
}

fn worker_storage(s: &Settings, recovery: ExactStorage) -> Res<WorkerStorage> {
    let endpoint = s.object_url()?;
    let access = read_secret(&s.s3_access_key_file, "invalid private S3 access key file")?;
    let secret = read_secret(&s.s3_secret_key_file, "invalid private S3 secret key file")?;
    let ca = s
        .s3_ca_file
        .as_ref()
        .map(|p| read_file(p, PEM_BYTES, false))
        .transpose();
    let ca = ca.map_err(|_| "invalid private S3 CA")?;
    let origin = endpoint.as_str().trim_end_matches('/');
    let reg = s.s3_region.as_str();
    let conn = |b, e| {
        ExactStorage::connect(origin, reg, &access, &secret, ca.as_deref(), b).map_err(|_| e)
    };
    let managed = conn(&s.s3_bucket, "private S3 configuration refused")?;
    let export = conn(
        &s.s3_export_bucket,
        "private export S3 configuration refused",
    )?;
    Ok(WorkerStorage {
        managed,
        recovery,
        export,
    })
}

fn recovery_storage(s: &Settings, root: Option<OwnedFd>) -> Res<(ExactStorage, bool)> {
    let key = s
        .backup_age_identity_file
        .as_deref()
        .ok_or("private backup age identity is required")?;
    let fd_mode = root.is_some();
    let recovery = match root {
        Some(fd) => ExactStorage::backup_root_from_fd(fd, key),
        None => {
            let dir = s
                .backup_root
                .as_deref()
                .unwrap_or(Path::new(DEFAULT_BACKUP_ROOT));
            ExactStorage::backup_root_with_identity(dir, key)
        }
    };
    Ok((
        recovery.map_err(|_| "private backup root unavailable")?,
        fd_mode,
    ))
}

fn pinned_identity(s: &Settings) -> Res<Identity> {
    let server_id = s
        .server_id
        .filter(|v| !v.is_nil())
        .ok_or("private worker requires pinned server identity")?;
    let incarnation = s
        .store_incarnation
        .filter(|v| !v.is_nil())
        .ok_or("private worker requires pinned installation incarnation")?;
    Ok(Identity {
        server_id,
        incarnation,
    })
}

async fn private_guard(pool: &sqlx::PgPool) -> Res<sqlx::pool::PoolConnection<sqlx::Postgres>> {
    let mut guard = pool
        .acquire()
        .await
        .map_err(|_| "private backup guard unavailable")?;
    guard.close_on_drop();
    let owned: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
        .bind(PRIVATE_LOCK)
        .fetch_one(&mut *guard)
        .await
        .map_err(|_| "private backup guard unavailable")?;
    owned
        .then_some(guard)
        .ok_or_else(|| "another private backup worker holds the lane".into())
}
