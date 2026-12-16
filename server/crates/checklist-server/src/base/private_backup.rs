use super::{
    application::key,
    dependencies,
    settings::{PEM_BYTES, Settings, read_file, read_secret},
};
use checklist_api_registry::registry::private_backup::{BackupWorker, WorkerStorage};
use checklist_object_operations::backups::{
    DEFAULT_BACKUP_ROOT, ExactStorage, publish_recovery_ready,
};
use checklist_store_admission::proof::AdmissionKey;
use checklist_store_core::Identity;
use checklist_store_runtime::Store;
use std::{error::Error, ffi::OsStr, os::fd::OwnedFd, path::Path, time::Duration};

const PRIVATE_LOCK: i64 = 0x434c_3349_4230;

pub(super) async fn run(root: Option<OwnedFd>) -> Result<(), Box<dyn Error>> {
    let settings = Settings::load()?;
    let (recovery, descriptor_mode) = recovery_storage(&settings, root)?;
    let database = dependencies::database(&settings).await?;
    let pool = database.as_ref().clone();
    let id = pinned_identity(&settings)?;
    let store = Store::for_verified_primary(
        pool.clone(),
        id,
        AdmissionKey::new(&key(&settings.admission_key_file)?),
    );
    store.public_authority_epoch().await?;
    let mut guard = private_guard(&pool).await?;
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
    let _scratch_owner = lock_scratch(&scratch)?;
    let mut worker = BackupWorker::new(pool, id.incarnation, storage, program, service, scratch)?;
    serve_worker(&mut worker, &store, &mut guard, descriptor_mode).await
}

pub async fn seal_object_delta(request: &OsStr) -> Result<(), Box<dyn Error>> {
    let request = checklist_object_delta::parse_request(request)?;
    let settings = Settings::load()?;
    let storage = worker_storage(&settings, recovery_storage(&settings, None)?.0)?;
    let db = dependencies::database(&settings).await?;
    checklist_object_delta::run(&request, db.as_ref(), &storage.managed, &storage.recovery).await
}

async fn serve_worker(
    worker: &mut BackupWorker,
    store: &Store,
    guard: &mut sqlx::PgConnection,
    descriptor_mode: bool,
) -> Result<(), Box<dyn Error>> {
    let shutdown = super::shutdown_signal()?;
    tokio::pin!(shutdown);
    let worker_loop = worker_loop(worker, store, guard, descriptor_mode);
    tokio::select! {
        _result = worker_loop => _result?,
        () = &mut shutdown => (),
    }
    Ok(())
}

async fn worker_loop(
    worker: &mut BackupWorker,
    store: &Store,
    guard: &mut sqlx::PgConnection,
    descriptor_mode: bool,
) -> Result<(), &'static str> {
    check_guard(guard).await?;
    if descriptor_mode {
        publish_recovery_ready()
            .await
            .map_err(|_| "private backup readiness could not be published")?;
    }
    loop {
        let active = match worker.turn(store).await {
            Ok(active) => active,
            Err(error) => {
                eprintln!("private worker turn refused [{}]", error.code());
                false
            }
        };
        if !active {
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
        check_guard(guard).await?;
    }
}

async fn check_guard(guard: &mut sqlx::PgConnection) -> Result<(), &'static str> {
    sqlx::query("SELECT 1")
        .execute(guard)
        .await
        .map_err(|_| "private backup guard disconnected")?;
    Ok(())
}

fn lock_scratch(scratch: &std::path::Path) -> Result<std::fs::File, Box<dyn Error>> {
    if !scratch.is_absolute()
        || !std::fs::symlink_metadata(scratch)
            .is_ok_and(|metadata| metadata.is_dir() && !metadata.file_type().is_symlink())
    {
        return Err("private scratch directory is unavailable".into());
    }
    let path = scratch.join("worker.lock");
    if std::fs::symlink_metadata(&path).is_ok_and(|metadata| !metadata.file_type().is_file()) {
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

fn worker_storage(
    settings: &Settings,
    recovery: ExactStorage,
) -> Result<WorkerStorage, Box<dyn Error>> {
    let endpoint = settings.object_url()?;
    let access = read_secret(
        &settings.s3_access_key_file,
        "invalid private S3 access key file",
    )?;
    let secret = read_secret(
        &settings.s3_secret_key_file,
        "invalid private S3 secret key file",
    )?;
    let ca = settings
        .s3_ca_file
        .as_ref()
        .map(|path| read_file(path, PEM_BYTES, false))
        .transpose()
        .map_err(|_| "invalid private S3 CA")?;
    let origin = endpoint.as_str().trim_end_matches('/');
    let connect = |bucket: &str, refused: &'static str| {
        ExactStorage::connect(
            origin,
            &settings.s3_region,
            &access,
            &secret,
            ca.as_deref(),
            bucket,
        )
        .map_err(|_| refused)
    };
    let managed = connect(&settings.s3_bucket, "private S3 configuration refused")?;
    let export = connect(
        &settings.s3_export_bucket,
        "private export S3 configuration refused",
    )?;
    Ok(WorkerStorage {
        managed,
        recovery,
        export,
    })
}

fn recovery_storage(
    settings: &Settings,
    root: Option<OwnedFd>,
) -> Result<(ExactStorage, bool), Box<dyn Error>> {
    let identity_file = settings
        .backup_age_identity_file
        .as_deref()
        .ok_or("private backup age identity is required")?;
    let descriptor_mode = root.is_some();
    let recovery = match root {
        Some(root) => ExactStorage::backup_root_from_fd(root, identity_file),
        None => ExactStorage::backup_root_with_identity(
            settings
                .backup_root
                .as_deref()
                .unwrap_or_else(|| Path::new(DEFAULT_BACKUP_ROOT)),
            identity_file,
        ),
    }
    .map_err(|_| "private backup root unavailable")?;
    Ok((recovery, descriptor_mode))
}
fn pinned_identity(settings: &Settings) -> Result<Identity, Box<dyn Error>> {
    let id = Identity {
        server_id: settings
            .server_id
            .ok_or("private worker requires pinned server identity")?,
        incarnation: settings
            .store_incarnation
            .ok_or("private worker requires pinned installation incarnation")?,
    };
    Ok(id)
}
async fn private_guard(
    pool: &sqlx::PgPool,
) -> Result<sqlx::pool::PoolConnection<sqlx::Postgres>, Box<dyn Error>> {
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
    if !owned {
        return Err("another private backup worker holds the lane".into());
    }
    Ok(guard)
}
