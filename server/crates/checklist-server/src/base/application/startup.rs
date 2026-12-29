use super::*;
use checklist_store_admission::proof::AdmissionKey;
use checklist_store_core::{Identity, InitialMode, Primary};
use checklist_store_integrations::IntegrationStore;
use sqlx::postgres::PgPoolOptions;
const PRIMARY_LOCK: i64 = 0x434c_3349_4130;

pub(super) struct Startup {
    pub(super) verifier: [u8; 32],
    pub(super) cursor_key: [u8; 32],
    pub(super) origin: Origin,
    pub(super) store: Arc<Store>,
    pub(super) worker_store: Arc<Store>,
    pub(super) hint_store: Arc<Store>,
    pub(super) listener_pool: PgPool,
    pub(super) primary: PoolConnection<Postgres>,
    pub(super) pool_owners: [Arc<PgPool>; 3],
}

impl Startup {
    pub(super) async fn open(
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
        // One holds the primary guard, one serves the maintenance turn, the others serve jobs.
        let background_pool = evicting_pool_lane(pool, 9, Duration::from_secs(5));
        let hint_pool = evicting_pool_lane(pool, 4, Duration::from_secs(2));
        let integration_pool = checklist_store_core::postgres::integration_pool_arc_from(pool);
        // Change wakes, job lane wakes and, with the web gateway, browser authority.
        let listener_pool = pool_lane(pool, 2 + u32::from(settings.web_gateway_peer.is_some()));
        let primary = primary_guard(&background_pool).await?;
        let identity = store_identity(settings, pool, configured).await?;
        let (store, worker_store, hint_store) = open_stores(
            pool,
            (&background_pool, &hint_pool, &integration_pool),
            identity,
            &admission_key,
        );
        verify_stores(&store, &worker_store).await?;
        Ok(Self {
            verifier,
            cursor_key,
            origin,
            store,
            worker_store,
            hint_store,
            listener_pool,
            primary,
            pool_owners: [background_pool, hint_pool, integration_pool],
        })
    }
}

fn open_stores(
    api_pool: &PgPool,
    lanes: (&PgPool, &PgPool, &PgPool),
    identity: Identity,
    admission_key: &[u8; 32],
) -> (Arc<Store>, Arc<Store>, Arc<Store>) {
    let shared = IntegrationStore::new(Arc::new(Primary::for_verified_primary(
        lanes.2.clone(),
        identity,
    )));
    let open = |lane: &PgPool| {
        Arc::new(Store::with_shared_integrations(
            lane.clone(),
            identity,
            AdmissionKey::new(admission_key),
            shared.clone(),
        ))
    };
    (open(api_pool), open(lanes.0), open(lanes.1))
}

async fn primary_guard(background_pool: &PgPool) -> Result<PoolConnection<Postgres>, &'static str> {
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
    owned
        .then_some(primary)
        .ok_or("another application runtime holds writer startup authority")
}

async fn store_identity(
    settings: &Settings,
    pool: &PgPool,
    configured: Option<Identity>,
) -> Result<Identity, &'static str> {
    if settings.migrate_on_start {
        let identity = configured.ok_or("new assembly migration requires pinned store identity")?;
        Store::migrate(pool, checklist_store_migrations::migrator())
            .await
            .map_err(|_| "application migration failed")?;
        Store::initialize(pool, identity, InitialMode::Writable)
            .await
            .map_err(|_| "application store initialization failed")?;
    }
    if let Some(identity) = configured {
        return Ok(identity);
    }
    let (server_id, incarnation): (Uuid, Uuid) =
        sqlx::query_as("SELECT server_id,incarnation FROM checklist.installation")
            .fetch_one(pool)
            .await
            .map_err(|_| "application store identity unavailable")?;
    Ok(Identity {
        server_id,
        incarnation,
    })
}

pub(in crate::base) fn evicting_pool_lane(
    primary: &PgPool,
    connections: u32,
    acquire_timeout: Duration,
) -> Arc<PgPool> {
    let options = (*primary.connect_options()).clone();
    checklist_store_core::postgres::open_evicting_pool(
        options,
        connections,
        acquire_timeout,
        checklist_store_core::postgres::DEFAULT_IDLE_TIMEOUT,
    )
}

pub(in crate::base) fn pool_lane(primary: &PgPool, connections: u32) -> PgPool {
    let options = (*primary.connect_options()).clone();
    PgPoolOptions::new()
        .max_connections(connections)
        .acquire_timeout(Duration::from_secs(2))
        .idle_timeout(checklist_store_core::postgres::DEFAULT_IDLE_TIMEOUT)
        .connect_lazy_with(checklist_store_core::postgres::configure_connect_options(
            options,
        ))
}

async fn verify_stores(store: &Store, worker_store: &Store) -> Result<(), &'static str> {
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
        .map_err(|_| "operation restart reconciliation failed")
}

pub(super) type Identities = (
    IdentityService,
    Arc<IdentityService>,
    Arc<HintIdentity>,
    OperatorAuthority,
);

pub(super) fn bind_identities(
    settings: &Settings,
    startup: &Startup,
) -> Result<Identities, &'static str> {
    let bind = |store: &Arc<Store>, msg| {
        IdentityService::new(
            store.clone(),
            startup.origin.clone(),
            &startup.verifier,
            settings.key_version,
        )
        .map_err(|_| msg)
    };
    let (identity_service, operator) = bind(&startup.store, "could not bind application identity")?;
    let t3_origin = settings
        .t3_origin
        .as_deref()
        .map(Origin::parse)
        .transpose()
        .map_err(|_| "invalid approved T3 origin")?;
    let (worker_identity, _) = bind(&startup.worker_store, "could not bind worker identity")?;
    let (hint_identity, _) = bind(&startup.hint_store, "could not bind hint identity")?;
    Ok((
        identity_service.with_t3_origin(t3_origin),
        Arc::new(worker_identity),
        hint_identity.access_handle(),
        operator,
    ))
}

pub(in crate::base) fn key(path: &Option<PathBuf>) -> Result<[u8; 32], &'static str> {
    let value = read_secret(path, "invalid application key file")?;
    decode_secret(&value).map_err(|_| "invalid application key encoding")
}

/// Starts the interrupted-upload reconciler on the job workers' verified primary, so
/// every reconcile write passes the store's admission fence (CL-784).
pub(super) fn upload_reconcile(
    source: Option<Arc<Maintenance>>,
    store: &Store,
) -> Option<tokio::task::JoinHandle<()>> {
    checklist_api::upload_reconcile::spawn(source, store.primary(), workers::log_all)
}

pub(super) fn browser_admin(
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
