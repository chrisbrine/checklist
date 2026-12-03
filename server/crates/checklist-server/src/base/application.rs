use super::{
    dependencies,
    framing::FrameBudget,
    settings::{PEM_BYTES, Settings, numeric_loopback, read_file, read_secret},
};
use axum::{
    http::{Extensions, StatusCode, uri::Authority},
    response::{IntoResponse, Response},
};
use checklist_api::registry::{
    self, BucketNames, Maintenance, MediaObjects, ObjectServices, Objects, Origin, Registry,
    Signer, Uuid,
};
use checklist_store::{
    Store,
    admission::AdmissionKey,
    base::{Identity, InitialMode},
    events::{Wake, WakeListener},
    identity::IdentityService,
    media_decisions::MediaDecisions,
    media_intake::MediaIntake,
    production::OperationServices,
    project_transfer::{ObjectStageReader, ProjectTransfer},
    retention_records::Retention,
};
use object_store::aws::AmazonS3;
use serde_json::Value;
use sqlx::{PgPool, Postgres, pool::PoolConnection, postgres::PgPoolOptions};
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::{
    sync::{OwnedSemaphorePermit, watch},
    task::JoinHandle,
    time::{interval, sleep, timeout},
};

const STARTUP_TIME: Duration = Duration::from_secs(60);
const PRIMARY_LOCK: i64 = 0x434c_3349_4130;

pub(super) struct Application {
    pub registry: Registry,
    pub store: Arc<Store>,
    handles: Vec<JoinHandle<()>>,
}

impl Drop for Application {
    fn drop(&mut self) {
        for handle in &self.handles {
            handle.abort();
        }
    }
}

impl Application {
    pub(super) async fn open(
        settings: &Settings,
        pool: &PgPool,
        authority: &Authority,
    ) -> Result<Option<Self>, &'static str> {
        if settings.identity_key_file.is_none() {
            return Ok(None);
        }
        timeout(STARTUP_TIME, Self::start(settings, pool, authority))
            .await
            .map_err(|_| "application startup timed out")?
            .map(Some)
    }

    async fn start(
        settings: &Settings,
        pool: &PgPool,
        authority: &Authority,
    ) -> Result<Self, &'static str> {
        let admission_key = key(&settings.admission_key_file)?;
        let verifier = key(&settings.identity_key_file)?;
        let cursor_key = key(&settings.cursor_key_file)?;
        if admission_key == verifier || cursor_key == verifier || admission_key == cursor_key {
            return Err("serve with independent application keys");
        }
        let default_origin = format!("https://{authority}");
        let origin = Origin::parse(settings.origin.as_deref().unwrap_or(&default_origin))
            .map_err(|_| "invalid HTTPS application origin")?;
        let configured =
            settings
                .server_id
                .zip(settings.store_incarnation)
                .map(|(server_id, incarnation)| Identity {
                    server_id,
                    incarnation,
                });
        let database_url = settings.database_url()?;
        if configured.is_none() && !numeric_loopback(&database_url) {
            return Err("remote production primary requires pinned store identity");
        }
        let background_pool = pool_lane(pool, 4);
        let listener_pool = pool_lane(pool, 1);
        let mut primary = background_pool
            .acquire()
            .await
            .map_err(|_| "primary guard unavailable")?;
        primary.close_on_drop();
        let owned: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
            .bind(PRIMARY_LOCK)
            .fetch_one(&mut *primary)
            .await
            .map_err(|_| "primary guard unavailable")?;
        if !owned {
            return Err("another application runtime holds writer startup authority");
        }
        if settings.migrate_on_start {
            let identity =
                configured.ok_or("new assembly migration requires pinned store identity")?;
            Store::migrate(pool)
                .await
                .map_err(|_| "application migration failed")?;
            Store::initialize(pool, identity, InitialMode::Writable)
                .await
                .map_err(|_| "application store initialization failed")?;
        }
        let identity = match configured {
            Some(identity) => identity,
            None => {
                let (server_id, incarnation): (Uuid, Uuid) =
                    sqlx::query_as("SELECT server_id,incarnation FROM checklist.installation")
                        .fetch_one(pool)
                        .await
                        .map_err(|_| "application store identity unavailable")?;
                Identity {
                    server_id,
                    incarnation,
                }
            }
        };
        let store = Arc::new(Store::for_verified_primary(
            pool.clone(),
            identity,
            AdmissionKey::new(&admission_key),
        ));
        let worker_store = Arc::new(Store::for_verified_primary(
            background_pool,
            identity,
            AdmissionKey::new(&admission_key),
        ));
        store
            .public_authority_epoch()
            .await
            .map_err(|_| "application primary identity verification failed")?;
        store
            .prepare_event_window()
            .await
            .map_err(|_| "application event window verification failed")?;
        worker_store
            .restart_http_operations()
            .await
            .map_err(|_| "operation restart reconciliation failed")?;
        let (identity_service, _) = IdentityService::new(
            store.clone(),
            origin.clone(),
            &verifier,
            settings.key_version,
        )
        .map_err(|_| "could not bind application identity")?;
        let t3_origin = settings.t3_origin.as_deref().map(Origin::parse).transpose()
            .map_err(|_| "invalid approved T3 origin")?;
        let identity_service = identity_service.with_t3_origin(t3_origin);
        let (worker_identity, _) = IdentityService::new(
            worker_store.clone(),
            origin.clone(),
            &verifier,
            settings.key_version,
        )
        .map_err(|_| "could not bind worker identity")?;
        let worker_identity = Arc::new(worker_identity);
        let (objects, bucket) = object_services(settings, pool).await?;
        let identity_service = identity_service.with_source_maintenance(
            objects.as_ref().map(|services| services.maintenance.clone()),
        );
        let stages = bucket
            .map(|bucket| {
                ObjectStageReader::new(
                    worker_store.clone(),
                    Arc::new(bucket),
                    &settings.s3_bucket,
                    &settings.s3_export_bucket,
                )
            })
            .transpose()
            .map_err(|_| "invalid project-transfer storage configuration")?;
        let services = OperationServices {
            intake: MediaIntake::new(
                worker_identity.clone(),
                worker_store.clone(),
                &verifier,
                settings.key_version,
                objects.as_ref().map(|services| services.media.clone()),
            ),
            decisions: MediaDecisions::new(
                worker_store.clone(),
                worker_identity.clone(),
                &verifier,
                settings.key_version,
            ),
            retention: Retention::new(worker_store.clone(), worker_identity.clone(), &verifier),
            transfer: ProjectTransfer::new(worker_store.clone(), worker_identity.clone()),
            stages,
        };
        let (notify, wakes) = watch::channel(());
        let registry = Registry::new(
            registry::Config {
                pool: pool.clone(),
                store: store.clone(),
                identity: Arc::new(identity_service),
                verifier,
                cursor_key,
                key_version: settings.key_version,
                origin,
                transfer_origin: settings.transfer_origin.clone(),
                objects,
            },
            wakes.clone(),
            project_json,
            project_raw,
            reserve,
        );
        let listen = tokio::spawn(listen(store.clone(), listener_pool, notify));
        let workers = tokio::spawn(workers(
            store.clone(),
            worker_store,
            worker_identity,
            services,
            primary,
            wakes,
        ));
        Ok(Self {
            registry,
            store,
            handles: vec![listen, workers],
        })
    }
}

pub(super) fn key(path: &Option<PathBuf>) -> Result<[u8; 32], &'static str> {
    let value = read_secret(path, "invalid application key file")?;
    registry::decode_secret(&value).map_err(|_| "invalid application key encoding")
}

fn pool_lane(primary: &PgPool, connections: u32) -> PgPool {
    PgPoolOptions::new()
        .max_connections(connections)
        .acquire_timeout(Duration::from_secs(2))
        .connect_lazy_with((*primary.connect_options()).clone())
}

async fn object_services(
    settings: &Settings,
    pool: &PgPool,
) -> Result<(Option<ObjectServices>, Option<AmazonS3>), &'static str> {
    let endpoint = settings.object_url()?;
    if endpoint.scheme() == "http" && !numeric_loopback(&endpoint) {
        // The base Compose health profile can still check its pinned internal
        // object endpoint. The byte clients require verified TLS or loopback.
        return Ok((None, None));
    }
    let access = read_secret(&settings.s3_access_key_file, "invalid S3 access key file")?;
    let secret = read_secret(&settings.s3_secret_key_file, "invalid S3 secret key file")?;
    let buckets = BucketNames::new(&settings.s3_bucket, &settings.s3_export_bucket)
        .map_err(|_| "invalid application buckets")?;
    let ca = settings
        .s3_ca_file
        .as_ref()
        .map(|path| read_file(path, PEM_BYTES, false))
        .transpose()
        .map_err(|_| "invalid S3 CA file")?;
    let maintenance = Maintenance::new(
        endpoint.as_str().trim_end_matches('/'),
        &settings.s3_region,
        &access,
        &secret,
        ca.as_deref(),
        buckets.clone(),
        pool.clone(),
    )
    .map_err(|_| "invalid application object configuration")?;
    let signer = settings
        .transfer_origin
        .as_ref()
        .map(|origin| {
            Signer::new(
                origin,
                &settings.s3_region,
                &access,
                &secret,
                buckets.clone(),
            )
            .map_err(|_| "invalid qualified transfer origin")
        })
        .transpose()?;
    let bucket = dependencies::object_client(settings, false).await?;
    Ok((
        Some(ObjectServices {
            objects: Arc::new(Objects::new(
                buckets.clone(),
                maintenance.clone(),
                signer.clone(),
            )),
            media: Arc::new(MediaObjects::new(
                Arc::new(maintenance.clone()),
                bucket.clone(),
                buckets,
                signer,
            )),
            maintenance: Arc::new(maintenance),
        }),
        Some(bucket),
    ))
}

fn project_json(extensions: &Extensions, data: &Value) -> Response {
    let Some(budget) = extensions.get::<FrameBudget>() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    match budget.project_json(data) {
        Ok(projection) => projection.into_response(),
        Err(error) => error.status().into_response(),
    }
}

fn project_raw(extensions: &Extensions, data: &str) -> Response {
    let Some(budget) = extensions.get::<FrameBudget>() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    match budget.project(|output| output.write_all(data.as_bytes())) {
        Ok(projection) => {
            let mut response = projection.into_response();
            response.headers_mut().insert(
                axum::http::header::CONTENT_TYPE,
                axum::http::HeaderValue::from_static("application/json"),
            );
            response
        }
        Err(error) => error.status().into_response(),
    }
}

fn reserve(extensions: &Extensions, bytes: usize) -> Option<OwnedSemaphorePermit> {
    extensions.get::<FrameBudget>()?.reserve(bytes).ok()
}

async fn listen(store: Arc<Store>, pool: PgPool, notify: watch::Sender<()>) {
    loop {
        store.flush_cache();
        notify.send_replace(());
        if let Ok(mut listener) = WakeListener::connect_pool(&pool).await {
            let mut checkpoint = store.advance_cache(None).await.ok();
            loop {
                match listener.next().await {
                    Ok(Wake::Changes) => {
                        checkpoint = store.advance_cache(checkpoint).await.ok();
                        if checkpoint.is_none() {
                            store.flush_cache();
                        }
                        notify.send_replace(());
                    }
                    Ok(Wake::Jobs) => {
                        notify.send_replace(());
                    }
                    Ok(Wake::Reconnected) | Err(_) => break,
                }
            }
        }
        sleep(Duration::from_secs(1)).await;
    }
}

async fn workers(
    primary_store: Arc<Store>,
    store: Arc<Store>,
    identity: Arc<IdentityService>,
    services: OperationServices,
    mut primary: PoolConnection<Postgres>,
    mut wakes: watch::Receiver<()>,
) {
    let owner = Uuid::new_v4();
    let mut timer = interval(Duration::from_secs(5));
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut maintenance = interval(Duration::from_secs(30));
    maintenance.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let day = Duration::from_secs(24 * 60 * 60);
    let mut partitions = tokio::time::interval_at(tokio::time::Instant::now() + day, day);
    partitions.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        let (maintenance_due, partitions_due) = tokio::select! {
            _ = timer.tick() => (false, false),
            _ = maintenance.tick() => (true, false),
            _ = partitions.tick() => (false, true),
            wake = wakes.changed() => {
                if wake.is_err() { return; }
                (false, false)
            }
        };
        if !matches!(
            timeout(
                Duration::from_secs(3),
                sqlx::query("SELECT 1").execute(&mut *primary)
            )
            .await,
            Ok(Ok(_))
        ) {
            primary_store.block_primary();
            store.block_primary();
            tracing::error!("verified primary guard disconnected");
            return;
        }
        if let Err(error) = identity.production_operation_turn(owner, &services).await {
            tracing::warn!(code = error.code(), "operation worker turn refused");
        }
        if let Err(error) = store.closed_evidence_turn(owner).await {
            tracing::warn!(code = error.code(), "closed evidence worker turn refused");
        }
        if let Err(error) = store.terminal_media_turn(owner).await {
            tracing::warn!(code = error.code(), "terminal media warning worker turn refused");
        }
        if partitions_due && let Err(error) = store.prepare_event_window().await {
            tracing::warn!(code = error.code(), "event window maintenance refused");
        }
        if maintenance_due {
            if let Err(error) = store.rearm_backup_waiters().await {
                tracing::warn!(code = error.code(), "verified backup wake refused");
            }
            if let Err(error) = store.retention_scan_turn().await {
                tracing::warn!(code = error.code(), "ticket retention scan refused");
            }
            if let Err(error) = store.observe_due_health().await {
                tracing::warn!(code = error.code(), "activity worker turn refused");
            }
            if let Err(error) = store.expire_receipts(100).await {
                tracing::warn!(code = error.code(), "receipt retirement turn refused");
            }
        }
    }
}
