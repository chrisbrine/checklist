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
use checklist_store_runtime::Store;
use checklist_store_runtime::identity::{IdentityService, OperatorAuthority};
use checklist_store_runtime::media_decisions::MediaDecisions;
use checklist_store_runtime::media_intake::{MediaIntake, MediaObjects};
use checklist_store_runtime::production::OperationServices;
use checklist_store_runtime::project_transfer::{ObjectStageReader, ProjectTransfer};
use checklist_store_runtime::retention_records::Retention;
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
        let startup = Startup::open(settings, pool, authority).await?;
        let (identity, worker_identity, operator) = bind_identities(
            settings,
            &startup.store,
            &startup.worker_store,
            &startup.origin,
            &startup.verifier,
        )?;
        let mut assembly = object_services(settings, pool, startup.store.identity()).await?;
        let source = assembly
            .objects
            .as_ref()
            .map(|objects| objects.maintenance.clone());
        let identity = Arc::new(identity.with_source_maintenance(source));
        let services = operation_services(
            settings,
            &startup.worker_store,
            &worker_identity,
            &startup.verifier,
            assembly.bucket.take(),
            &assembly.objects,
        )?;
        let (notify, wakes) = watch::channel(());
        let admin = browser_admin(settings, identity.clone(), operator)?;
        let config = registry_config(pool, &startup, identity, settings.key_version, assembly);
        let (registry, delivery_hints, inactive_hints) = assemble_registry(config, wakes.clone());
        let (mut handles, browser_wakes) = listen::start(
            startup.store.clone(),
            startup.listener_pool,
            notify,
            settings.web_gateway_peer.is_some(),
        );
        handles.extend(admin);
        handles.push(tokio::spawn(workers(
            startup.store.clone(),
            startup.worker_store,
            worker_identity,
            services,
            startup.primary,
            wakes,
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

fn registry_config(
    pool: &PgPool,
    startup: &Startup,
    identity: Arc<IdentityService>,
    key_version: i32,
    assembly: ObjectAssembly,
) -> registry::Config {
    registry::Config {
        pool: pool.clone(),
        store: startup.store.clone(),
        identity,
        verifier: startup.verifier,
        cursor_key: startup.cursor_key,
        key_version,
        origin: startup.origin.clone(),
        transfer_origin: assembly.transfer_origin,
        objects: assembly.objects,
    }
}

fn assemble_registry(
    config: registry::Config,
    wakes: watch::Receiver<()>,
) -> (Registry, axum::Router, axum::Router) {
    let identity = config.identity.access_handle();
    let cursor = checklist_store_activity_service::activity::CursorKey::new(
        config.key_version as u32,
        config.cursor_key,
    );
    let delivery = super::host_hints::hint_router(identity.clone(), wakes.clone(), cursor);
    let inactive = super::host_hints::inactive_hint_router(identity);
    (registry(config, wakes), delivery, inactive)
}

fn operation_services(
    settings: &Settings,
    worker_store: &Arc<Store>,
    worker_identity: &Arc<IdentityService>,
    verifier: &[u8; 32],
    bucket: Option<AmazonS3>,
    objects: &Option<ObjectServices>,
) -> Result<OperationServices, &'static str> {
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
    Ok(OperationServices {
        intake: MediaIntake::new(
            worker_identity.clone(),
            worker_store.clone(),
            verifier,
            settings.key_version,
            objects.as_ref().map(|services| services.media.clone()),
        ),
        decisions: MediaDecisions::new(
            worker_store.clone(),
            worker_identity.clone(),
            verifier,
            settings.key_version,
        ),
        retention: Retention::new(worker_store.clone(), worker_identity.clone(), verifier),
        transfer: ProjectTransfer::new(worker_store.clone(), worker_identity.clone()),
        stages,
        backup_schedule: settings.backup_schedule()?,
    })
}

pub(super) fn key(path: &Option<PathBuf>) -> Result<[u8; 32], &'static str> {
    let value = read_secret(path, "invalid application key file")?;
    decode_secret(&value).map_err(|_| "invalid application key encoding")
}

#[derive(Default)]
struct ObjectAssembly {
    objects: Option<ObjectServices>,
    bucket: Option<AmazonS3>,
    transfer_origin: Option<String>,
}

async fn object_services(
    settings: &Settings,
    pool: &PgPool,
    identity: Identity,
) -> Result<ObjectAssembly, &'static str> {
    let endpoint = settings.object_url()?;
    if endpoint.scheme() == "http" && !numeric_loopback(&endpoint) {
        // The base Compose health profile can still check its pinned internal
        // object endpoint. The byte clients require verified TLS or loopback.
        return Ok(ObjectAssembly::default());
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
    Ok(ObjectAssembly {
        objects: Some(ObjectServices {
            objects: Arc::new(objects),
            media: Arc::new(media),
            maintenance,
        }),
        bucket: Some(bucket),
        transfer_origin,
    })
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
    let mut schedule = backup_schedule::ScheduleTurns::new(services.backup_schedule);
    loop {
        let (maintenance_due, partitions_due) = tokio::select! {
            _ = timer.tick() => (false, false),
            _ = maintenance.tick() => (true, false),
            _ = partitions.tick() => (false, true),
            _wake = wakes.changed() => {
                if _wake.is_err() { return; }
                (false, false)
            }
        };
        if !check_primary(&primary_store, &store, &mut primary).await {
            return;
        }
        operation_turn(&identity, &services, &store, owner).await;
        if partitions_due {
            prepare_partitions(&store).await;
        }
        if maintenance_due {
            maintenance_turn(&store, &mut schedule).await;
        }
    }
}

async fn check_primary(
    primary_store: &Store,
    store: &Store,
    primary: &mut PoolConnection<Postgres>,
) -> bool {
    if !matches!(
        timeout(
            Duration::from_secs(3),
            sqlx::query("SELECT 1").execute(&mut **primary)
        )
        .await,
        Ok(Ok(_))
    ) {
        primary_store.block_primary();
        store.block_primary();
        tracing::error!("verified primary guard disconnected");
        return false;
    }
    true
}

async fn operation_turn(
    identity: &IdentityService,
    services: &OperationServices,
    store: &Store,
    owner: Uuid,
) {
    if let Err(error) = identity.production_operation_turn(owner, services).await {
        operation_refused(error);
    }
    if let Err(error) = store.closed_evidence_turn(owner).await {
        closed_evidence_refused(error);
    }
    if let Err(error) = store.terminal_media_turn(owner).await {
        terminal_media_refused(error);
    }
}

async fn prepare_partitions(store: &Store) {
    if let Err(error) = store.prepare_event_window().await {
        tracing::warn!(code = error.code(), "event window maintenance refused");
    }
}

async fn maintenance_turn(store: &Store, schedule: &mut backup_schedule::ScheduleTurns) {
    if let Err(error) = store.rearm_backup_waiters().await {
        backup_wake_refused(error);
    }
    schedule.run(store).await;
    if let Err(error) = store.retention_scan_turn().await {
        retention_scan_refused(error);
    }
    if let Err(error) = store.observe_due_health().await {
        activity_refused(error);
    }
    if let Err(error) = store.expire_receipts(100).await {
        receipt_retirement_refused(error);
    }
}

fn bind_identities(
    settings: &Settings,
    store: &Arc<Store>,
    worker_store: &Arc<Store>,
    origin: &Origin,
    verifier: &[u8; 32],
) -> Result<(IdentityService, Arc<IdentityService>, OperatorAuthority), &'static str> {
    let (identity_service, operator) = IdentityService::new(
        store.clone(),
        origin.clone(),
        verifier,
        settings.key_version,
    )
    .map_err(|_| "could not bind application identity")?;
    let t3_origin = settings
        .t3_origin
        .as_deref()
        .map(Origin::parse)
        .transpose()
        .map_err(|_| "invalid approved T3 origin")?;
    let identity_service = identity_service.with_t3_origin(t3_origin);
    let (worker_identity, _) = IdentityService::new(
        worker_store.clone(),
        origin.clone(),
        verifier,
        settings.key_version,
    )
    .map_err(|_| "could not bind worker identity")?;
    let worker_identity = Arc::new(worker_identity);
    Ok((identity_service, worker_identity, operator))
}

fn registry(config: registry::Config, wakes: watch::Receiver<()>) -> Registry {
    Registry::new(config, wakes, project_json, project_raw, reserve)
}

fn operation_refused(error: checklist_store_core::Error) {
    tracing::warn!(code = error.code(), "operation worker turn refused");
}

fn closed_evidence_refused(error: checklist_store_core::Error) {
    tracing::warn!(code = error.code(), "closed evidence worker turn refused");
}

fn terminal_media_refused(error: checklist_store_core::Error) {
    tracing::warn!(
        code = error.code(),
        "terminal media warning worker turn refused"
    );
}

fn backup_wake_refused(error: checklist_store_core::Error) {
    tracing::warn!(code = error.code(), "verified backup wake refused");
}

fn retention_scan_refused(error: checklist_store_core::Error) {
    tracing::warn!(code = error.code(), "ticket retention scan refused");
}

fn activity_refused(error: checklist_store_core::Error) {
    tracing::warn!(code = error.code(), "activity worker turn refused");
}

fn receipt_retirement_refused(error: checklist_store_core::Error) {
    tracing::warn!(code = error.code(), "receipt retirement turn refused");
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
