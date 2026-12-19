mod backup_schedule;
mod listen;
pub(super) mod startup;
mod transfer_profile;
use super::{
    browser_admin::Admin,
    browser_ingress::BrowserWakes,
    dependencies,
    framing::FrameBudget,
    settings::{PEM_BYTES, Settings, numeric_loopback, read_file, read_secret},
};
use axum::{
    http::{Extensions, StatusCode, uri::Authority},
    response::{IntoResponse, Response},
};
use checklist_api_registry::registry::{self, ObjectServices, Registry};
use checklist_domain::identity::{Origin, decode_secret};
use checklist_object_operations::{
    backend::{BucketNames, Maintenance, MaintenanceEndpoint, Signer},
    versions::Objects,
};
use checklist_store_core::Identity;
use checklist_store_runtime::{
    Store,
    desktop_observations::HintIdentity,
    identity::{IdentityService, OperatorAuthority},
    media_decisions::MediaDecisions,
    media_intake::{MediaIntake, MediaObjects},
    production::{JobLane, LaneDriver, OperationServices},
    project_transfer::{ObjectStageReader, ProjectTransfer},
    retention_records::Retention,
};
use object_store::aws::AmazonS3;
use serde_json::Value;
use sqlx::{PgPool, Postgres, pool::PoolConnection};
use startup::Startup;
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::{
    sync::{OwnedSemaphorePermit, watch},
    task::JoinHandle,
    time::{interval, timeout},
};
use uuid::Uuid;

const STARTUP_TIME: Duration = Duration::from_secs(60);

pub(super) struct Application {
    pub registry: Registry,
    pub store: Arc<Store>,
    pub(super) delivery_hints: axum::Router,
    pub(super) inactive_hints: axum::Router,
    handles: Vec<JoinHandle<()>>,
    pub(super) browser_wakes: watch::Receiver<Option<u64>>,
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
        shutdown: watch::Receiver<bool>,
    ) -> Result<Option<Self>, &'static str> {
        if settings.identity_key_file.is_none() {
            return Ok(None);
        }
        timeout(
            STARTUP_TIME,
            Self::start(settings, pool, authority, shutdown),
        )
        .await
        .map_err(|_| "application startup timed out")?
        .map(Some)
    }

    async fn start(
        settings: &Settings,
        pool: &PgPool,
        authority: &Authority,
        shutdown: watch::Receiver<bool>,
    ) -> Result<Self, &'static str> {
        let startup = Startup::open(settings, pool, authority).await?;
        let (identity, worker_identity, hint_identity, operator) =
            startup::bind_identities(settings, &startup)?;
        let (objects, mut bucket, transfer_origin) =
            object_services(settings, pool, startup.store.identity()).await?;
        let source = objects.as_ref().map(|o| o.maintenance.clone());
        let identity = Arc::new(identity.with_source_maintenance(source));
        let services = operation_services(
            settings,
            &startup,
            &worker_identity,
            bucket.take(),
            &objects,
        )?;
        let (notify, wakes) = watch::channel(());
        let admin = browser_admin(settings, identity.clone(), operator)?;
        let (registry, delivery_hints, inactive_hints) = assemble_registry(
            pool,
            &startup,
            (identity, hint_identity),
            (settings.key_version, (objects, None, transfer_origin)),
            (wakes, shutdown),
        );
        let lanes = JobLane::driver(services.stages.is_some(), startup.listener_pool.clone());
        let (mut handles, browser_wakes) = listen::start(
            startup.store.clone(),
            startup.listener_pool,
            notify,
            settings.web_gateway_peer.is_some(),
        );
        handles.extend(admin);
        let stores = [
            startup.store.clone(),
            startup.worker_store,
            startup.hint_store,
        ];
        handles.push(tokio::spawn(workers(
            stores,
            worker_identity,
            services,
            startup.primary,
            lanes,
        )));
        Ok(Self {
            registry,
            store: startup.store,
            delivery_hints,
            inactive_hints,
            handles,
            browser_wakes,
        })
    }
}

fn assemble_registry(
    pool: &PgPool,
    startup: &Startup,
    (identity, hint_identity): (Arc<IdentityService>, Arc<HintIdentity>),
    (key_version, assembly): (i32, ObjectAssembly),
    (wakes, shutdown): (watch::Receiver<()>, watch::Receiver<bool>),
) -> (Registry, axum::Router, axum::Router) {
    let config = registry::Config {
        pool: pool.clone(),
        store: startup.store.clone(),
        identity,
        verifier: startup.verifier,
        cursor_key: startup.cursor_key,
        key_version,
        origin: startup.origin.clone(),
        transfer_origin: assembly.2,
        objects: assembly.0,
    };
    let cursor = checklist_store_activity_service::activity::CursorKey::new(
        key_version as u32,
        startup.cursor_key,
    );
    let delivery =
        super::host_hints::hint_router(hint_identity.clone(), wakes.clone(), shutdown, cursor);
    let inactive = super::host_hints::inactive_hint_router(hint_identity);
    (
        Registry::new(config, wakes, project_json, project_raw, reserve),
        delivery,
        inactive,
    )
}

fn operation_services(
    settings: &Settings,
    startup: &Startup,
    worker_identity: &Arc<IdentityService>,
    bucket: Option<AmazonS3>,
    objects: &Option<ObjectServices>,
) -> Result<OperationServices, &'static str> {
    let (store, verifier) = (&startup.worker_store, &startup.verifier);
    let stages = bucket
        .map(|b| {
            ObjectStageReader::new(
                store.clone(),
                Arc::new(b),
                &settings.s3_bucket,
                &settings.s3_export_bucket,
            )
        })
        .transpose()
        .map_err(|_| "invalid project-transfer storage configuration")?;
    Ok(OperationServices {
        intake: MediaIntake::new(
            worker_identity.clone(),
            store.clone(),
            verifier,
            settings.key_version,
            objects.as_ref().map(|s| s.media.clone()),
        ),
        decisions: MediaDecisions::new(
            store.clone(),
            worker_identity.clone(),
            verifier,
            settings.key_version,
        ),
        retention: Retention::new(store.clone(), worker_identity.clone(), verifier),
        transfer: ProjectTransfer::new(store.clone(), worker_identity.clone()),
        stages,
        backup_schedule: settings.backup_schedule()?,
    })
}

pub(super) fn key(path: &Option<PathBuf>) -> Result<[u8; 32], &'static str> {
    let value = read_secret(path, "invalid application key file")?;
    decode_secret(&value).map_err(|_| "invalid application key encoding")
}

type ObjectAssembly = (Option<ObjectServices>, Option<AmazonS3>, Option<String>);

async fn object_services(
    settings: &Settings,
    pool: &PgPool,
    identity: Identity,
) -> Result<ObjectAssembly, &'static str> {
    let endpoint = settings.object_url()?;
    if endpoint.scheme() == "http" && !numeric_loopback(&endpoint) {
        // The base Compose health profile can still check its pinned internal
        // object endpoint. The byte clients require verified TLS or loopback.
        return Ok((None, None, None));
    }
    let access = read_secret(&settings.s3_access_key_file, "invalid S3 access key file")?;
    let secret = read_secret(&settings.s3_secret_key_file, "invalid S3 secret key file")?;
    let buckets = BucketNames::new(&settings.s3_bucket, &settings.s3_export_bucket)
        .map_err(|_| "invalid application buckets")?;
    let ca = settings
        .s3_ca_file
        .as_deref()
        .map(|path| read_file(path, PEM_BYTES, false))
        .transpose()
        .map_err(|_| "invalid S3 CA file")?;
    let maintenance = Maintenance::new(
        MaintenanceEndpoint {
            url: endpoint.as_str().trim_end_matches('/'),
            region: &settings.s3_region,
            key: &access,
            secret: &secret,
            ca: ca.as_deref(),
        },
        buckets.clone(),
        pool.clone(),
    )
    .map_err(|_| "invalid application object configuration")?;
    let signer = transfer_profile::qualified_origin(settings, identity, &endpoint)
        .map(|origin| {
            Signer::new(
                origin.as_str(),
                &settings.s3_region,
                &access,
                &secret,
                buckets.clone(),
            )
        })
        .transpose()
        .map_err(|_| "invalid qualified transfer signer configuration")?;
    let transfer_origin = signer
        .as_ref()
        .map(|signer| signer.advertised_origin().to_owned());
    let bucket = dependencies::object_client(settings, false).await?;
    let objects = Objects::new(buckets.clone(), maintenance.clone(), signer.clone());
    let maintenance = Arc::new(maintenance);
    let media = MediaObjects::new(maintenance.clone(), bucket.clone(), buckets, signer);
    Ok((
        Some(ObjectServices {
            objects: Arc::new(objects),
            media: Arc::new(media),
            maintenance,
        }),
        Some(bucket),
        transfer_origin,
    ))
}

fn project_json(extensions: &Extensions, data: &Value) -> Response {
    match extensions.get::<FrameBudget>() {
        Some(b) => b
            .project_json(data)
            .map_or_else(|e| e.status().into_response(), IntoResponse::into_response),
        None => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

fn project_raw(extensions: &Extensions, data: &str) -> Response {
    let Some(budget) = extensions.get::<FrameBudget>() else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    match budget.project(|out| out.write_all(data.as_bytes())) {
        Ok(projection) => (
            [(axum::http::header::CONTENT_TYPE, "application/json")],
            projection,
        )
            .into_response(),
        Err(error) => error.status().into_response(),
    }
}

fn reserve(extensions: &Extensions, bytes: usize) -> Option<OwnedSemaphorePermit> {
    extensions.get::<FrameBudget>()?.reserve(bytes).ok()
}

fn skip_tick(mut timer: tokio::time::Interval) -> tokio::time::Interval {
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    timer
}

async fn workers(
    stores: [Arc<Store>; 3],
    identity: Arc<IdentityService>,
    services: OperationServices,
    mut primary: PoolConnection<Postgres>,
    mut lanes: LaneDriver,
) {
    let owner = Uuid::new_v4();
    let day = Duration::from_secs(24 * 60 * 60);
    let tomorrow = tokio::time::Instant::now() + day;
    let mut timers = [
        skip_tick(interval(Duration::from_secs(5))),
        skip_tick(interval(Duration::from_secs(30))),
        skip_tick(tokio::time::interval_at(tomorrow, day)),
    ];
    let mut schedule = backup_schedule::ScheduleTurns::new(services.backup_schedule);
    loop {
        let tick = next_tick(&mut timers, &lanes).await;
        if !check_primary(&stores, &mut primary).await {
            return;
        }
        let worker = &stores[1];
        match tick {
            Tick::Verify => (),
            Tick::Jobs => log_all(identity.job_pass(&mut lanes, owner, &services).await),
            Tick::Partitions => log_err(
                worker.prepare_event_window().await,
                "event window maintenance refused",
            ),
            Tick::Maintenance => maintenance_turn(worker, &mut schedule).await,
        }
    }
}

enum Tick {
    Verify,
    Maintenance,
    Partitions,
    Jobs,
}

/// The 5 s timer keeps verifying the primary; job lanes wake on their own.
async fn next_tick(timers: &mut [tokio::time::Interval; 3], lanes: &LaneDriver) -> Tick {
    let [verify, maintenance, partitions] = timers;
    tokio::select! {
        _ = verify.tick() => Tick::Verify,
        _ = maintenance.tick() => Tick::Maintenance,
        _ = partitions.tick() => Tick::Partitions,
        () = lanes.ready() => Tick::Jobs,
    }
}

fn log_all(errors: Vec<checklist_store_core::Error>) {
    for error in errors {
        tracing::warn!(code = error.code(), "job worker turn refused");
    }
}

async fn check_primary(stores: &[Arc<Store>; 3], primary: &mut PoolConnection<Postgres>) -> bool {
    let check = sqlx::query("SELECT 1").execute(&mut **primary);
    if !matches!(timeout(Duration::from_secs(3), check).await, Ok(Ok(_))) {
        for store in stores {
            store.block_primary();
        }
        tracing::error!("verified primary guard disconnected");
        return false;
    }
    true
}

async fn maintenance_turn(store: &Store, schedule: &mut backup_schedule::ScheduleTurns) {
    log_err(
        store.rearm_backup_waiters().await,
        "verified backup wake refused",
    );
    schedule.run(store).await;
    log_err(
        store.retention_scan_turn().await,
        "ticket retention scan refused",
    );
    log_err(
        store.observe_due_health().await,
        "activity worker turn refused",
    );
    log_err(
        store.expire_receipts(100).await,
        "receipt retirement turn refused",
    );
}

fn log_err<T>(result: Result<T, checklist_store_core::Error>, message: &'static str) {
    if let Err(error) = result {
        tracing::warn!(code = error.code(), "{message}");
    }
}

fn browser_admin(
    settings: &Settings,
    identity: Arc<IdentityService>,
    operator: OperatorAuthority,
) -> Result<Option<JoinHandle<()>>, &'static str> {
    let Some(path) = &settings.browser_admin_socket else {
        return Ok(None);
    };
    let origin =
        Origin::parse(&settings.browser_web_origin).map_err(|_| "invalid browser web origin")?;
    Admin::new(identity, operator, origin)
        .spawn(path)
        .map(Some)
        .map_err(|_| "could not bind private browser admin socket")
}
