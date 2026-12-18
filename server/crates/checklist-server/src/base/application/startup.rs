use super::*;
use checklist_store_admission::proof::AdmissionKey;
use checklist_store_core::{Identity, InitialMode};
use sqlx::postgres::PgPoolOptions;
const PRIMARY_LOCK: i64 = 0x434c_3349_4130;

pub(super) struct Startup {
    pub(super) verifier: [u8; 32],
    pub(super) cursor_key: [u8; 32],
    pub(super) origin: Origin,
    pub(super) store: Arc<Store>,
    pub(super) worker_store: Arc<Store>,
    pub(super) listener_pool: PgPool,
    pub(super) primary: PoolConnection<Postgres>,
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
        let background_pool = pool_lane(pool, 8);
        let listener_pool = pool_lane(pool, 1 + u32::from(settings.web_gateway_peer.is_some()));
        let primary = primary_guard(&background_pool).await?;
        let identity = store_identity(settings, pool, configured).await?;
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
        verify_stores(&store, &worker_store).await?;
        Ok(Self {
            verifier,
            cursor_key,
            origin,
            store,
            worker_store,
            listener_pool,
            primary,
        })
    }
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
    if !owned {
        return Err("another application runtime holds writer startup authority");
    }
    Ok(primary)
}

async fn store_identity(
    settings: &Settings,
    pool: &PgPool,
    configured: Option<Identity>,
) -> Result<Identity, &'static str> {
    if settings.migrate_on_start {
        let identity = configured.ok_or("new assembly migration requires pinned store identity")?;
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
    Ok(identity)
}

pub(in crate::base) fn pool_lane(primary: &PgPool, connections: u32) -> PgPool {
    let options = (*primary.connect_options()).clone();
    PgPoolOptions::new()
        .max_connections(connections)
        .acquire_timeout(Duration::from_secs(2))
        .connect_lazy_with(checklist_store_core::postgres::configure_connect_options(options))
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
        .map_err(|_| "operation restart reconciliation failed")?;
    Ok(())
}
