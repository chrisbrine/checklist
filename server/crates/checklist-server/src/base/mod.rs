mod application;
mod browser_admin;
mod browser_ingress;
mod browser_ingress_events;
mod cutover_owner_grant;
mod dependencies;
#[cfg(test)]
mod framing_number_tests;
mod health;
mod host_hints;
mod listener;
#[cfg(test)]
mod logging_tests;
#[cfg(feature = "difftest-fixture")]
pub mod parts;
mod private_backup;
mod protect_upgrade;
mod routing;
mod settings;
mod tls;
mod webhook_ingress;
use axum::{Router, http::uri::Authority};
use axum_server::{Control, Handle, Server, tls_rustls::RustlsAcceptor};
pub use browser_admin::run_browser_admin_client;
#[cfg(feature = "difftest-fixture")]
pub use browser_ingress::serve_browser_ingress_fixture;
pub use checklist_api::base::framing;
use checklist_store_runtime::{Store, identity::init_process_identity};
pub use cutover_owner_grant::{grant_cutover_owner_project, running::grant_owner_projects};
use framing::{FrameBudget, FrameKind};
use health::Probes;
#[cfg(feature = "difftest-fixture")]
pub use host_hints::hint_router_for_fixture;
use listener::{LimitedListener, Peer, TransportOutput};
#[cfg(feature = "difftest-fixture")]
pub use private_backup::seal_object_delta_for_fixture;
pub use private_backup::{run as run_private_backup_worker, seal_object_delta};
pub use protect_upgrade::protect_upgrade_backup;
#[cfg(feature = "difftest-fixture")]
pub use protect_upgrade::protect_upgrade_backup_for_fixture;
use settings::Settings;
use std::{error::Error, io::Write, time::Duration};
use tokio::{net::TcpListener, signal, time::timeout};
use tracing_subscriber::{EnvFilter, filter::filter_fn, fmt::MakeWriter, prelude::*};
const DRAIN_TIMEOUT: Duration = Duration::from_secs(5);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(3);
const HEADER_TIMEOUT: Duration = Duration::from_secs(3);
const CLIENT_CONNECTIONS: usize = 96;
const OPERATOR_CONNECTIONS: usize = 8;
pub async fn run() -> Result<(), Box<dyn Error>> {
    serve(Router::new(), Router::new(), true).await
}
pub async fn migrate_only() -> Result<(), Box<dyn Error>> {
    let settings = Settings::load()?;
    let pool = dependencies::database_at(&settings, settings.migration_database_url()?).await?;
    Store::migrate(&pool, checklist_store_migrations::migrator())
        .await
        .map_err(|_| "database migration failed")?;
    let mut connection = pool
        .acquire()
        .await
        .map_err(|_| "could not connect to read migration ledger")?;
    let ledger = dependencies::migration_ledger(&mut connection)
        .await
        .map_err(|_| "could not read migration ledger")?
        .ok_or("migration ledger does not match this server")?;
    let mut output = std::io::stdout().lock();
    for (version, checksum, success) in ledger {
        write!(output, "{version}:")?;
        for byte in checksum {
            write!(output, "{byte:02x}")?;
        }
        writeln!(output, ":{success}")?;
    }
    Ok(output.flush()?)
}
/// Explicit document routes receive the larger ingress limit. Both routers
/// share the request, decode and queued output budget.
#[cfg(feature = "difftest-fixture")]
pub async fn run_with_routes(application: Router, documents: Router) -> Result<(), Box<dyn Error>> {
    serve(application, documents, false).await
}
async fn serve(
    application: Router,
    documents: Router,
    composed: bool,
) -> Result<(), Box<dyn Error>> {
    initialize_process();
    let config = Settings::load()?;
    let tls = tls::configure(&config).await?;
    let (database, objects) = tokio::try_join!(
        dependencies::database(&config),
        dependencies::objects(&config)
    )?;
    let postgres = database.as_ref().clone();
    let mut probes = Probes::new(postgres.clone(), objects, config.migrate_on_start);
    let (client, operator, client_authority, operator_authority) = bind_listeners(&config).await?;
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let runtime = if composed {
        application::Application::open(&config, &postgres, &client_authority, shutdown_rx).await?
    } else {
        None
    };
    let (client_routes, operator_routes) = compose_routes(
        application,
        documents,
        &runtime,
        &mut probes,
        operator_authority,
        composed.then_some(&config),
    );
    let client_routes =
        listener::client_connection(routing::authority_ingress(client_routes, client_authority));
    let shutdown = shutdown_signal()?;
    let control = Control::new();
    let client = bounded_server(client, CLIENT_CONNECTIONS, &control);
    let operator = bounded_server(operator, OPERATOR_CONNECTIONS, &control);
    let client = serve_client(client, client_routes, tls);
    let serve = async move {
        tokio::try_join!(client, operator.serve(operator_routes.into_make_service()))
    };
    tokio::pin!(serve);
    migrate_probe(
        config.migrate_on_start && runtime.is_none(),
        &probes,
        postgres,
    );
    log_listening();
    tokio::select! {
        _result = &mut serve => { _result?; }
        () = shutdown => {
            probes.start_quiescing();
            let _ = shutdown_tx.send(true);
            control.graceful_shutdown(Some(DRAIN_TIMEOUT));
            if let Ok(result) = timeout(DRAIN_TIMEOUT, &mut serve).await {
                result?;
            }
        }
    }
    log_stopped();
    Ok(())
}
fn bounded_server(socket: TcpListener, connections: usize, control: &Control) -> Server<Peer> {
    let mut server = Server::from_listener(LimitedListener::new(socket, connections))
        .handle(Handle::with_control(control.clone()))
        .http1_only()
        .first_request_timeout(HEADER_TIMEOUT);
    server
        .http_builder()
        .http1()
        .header_read_timeout(HEADER_TIMEOUT)
        .max_headers(64)
        .max_buf_size(32 * 1024)
        // Keep the charged body Bytes in Hyper's write queue until consumed by
        // the transport. Flattening copies the body and drops its permits early.
        .writev(true);
    server
}
fn shutdown_signal() -> std::io::Result<impl Future<Output = ()>> {
    #[cfg(unix)]
    let mut terminate = signal::unix::signal(signal::unix::SignalKind::terminate())?;
    Ok(async move {
        #[cfg(unix)]
        tokio::select! {
            _ = terminate.recv() => tracing::info!(signal = "SIGTERM", "shutting down"),
            _result = signal::ctrl_c() => log_interrupt(_result),
        }
        #[cfg(not(unix))]
        log_interrupt(signal::ctrl_c().await);
    })
}
fn log_interrupt(result: std::io::Result<()>) {
    if result.is_ok() {
        tracing::info!(signal = "SIGINT", "shutting down");
    } else {
        log_interrupt_error();
    }
}
fn log_interrupt_error() {
    tracing::error!("could not listen for SIGINT");
}
fn initialize_process() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let level = EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into());
    log_subscriber(std::io::stdout, level).init();
    std::panic::set_hook(Box::new(|_| tracing::error!("server task panicked")));
    if let Some(reason) = init_process_identity().fallback_reason() {
        tracing::warn!(reason, "executable identity fell back from /proc/self/exe");
    }
}
/// Global filters only. A per-layer filter's thread-local mark, left by a `log` check that never
/// dispatches (SQLx, after each statement), dropped that thread's next server line (CL-692).
fn log_subscriber<W>(writer: W, level: EnvFilter) -> impl tracing::Subscriber + Send + Sync
where
    W: for<'writer> MakeWriter<'writer> + Send + Sync + 'static,
{
    tracing_subscriber::registry()
        .with(filter_fn(|m| m.target().starts_with("checklist_server::")))
        .with(level)
        .with(tracing_subscriber::fmt::layer().json().with_writer(writer))
}
async fn bind_listeners(
    config: &Settings,
) -> Result<(TcpListener, TcpListener, Authority, Authority), Box<dyn Error>> {
    let client = TcpListener::bind(config.listen_addr)
        .await
        .map_err(|_| "could not bind client listener")?;
    let operator = TcpListener::bind(config.operator_listen_addr)
        .await
        .map_err(|_| "could not bind operator listener")?;
    let operator_authority = operator.local_addr()?.to_string().parse()?;
    let client_authority = match &config.authority {
        Some(authority) => authority.0.clone(),
        None => client.local_addr()?.to_string().parse::<Authority>()?,
    };
    Ok((client, operator, client_authority, operator_authority))
}
fn compose_routes(
    application: Router,
    documents: Router,
    runtime: &Option<application::Application>,
    probes: &mut Probes,
    operator_authority: Authority,
    config: Option<&Settings>,
) -> (Router, Router) {
    let budget = FrameBudget::default();
    let (application, documents, streams, mcp, webhooks) = if let Some(runtime) = &runtime {
        let routes = runtime.registry.routers();
        probes.attach_store(runtime.store.clone());
        probes.finish_starting();
        let mcp = runtime.registry.protect_mcp(routing::application_ingress(
            routes.mcp,
            budget.clone(),
            FrameKind::Ordinary,
        ));
        (
            application
                .merge(routes.ordinary)
                .merge(runtime.inactive_hints.clone()),
            documents.merge(routes.documents),
            routes.streams.merge(runtime.delivery_hints.clone()),
            mcp,
            routes.webhooks,
        )
    } else {
        let empty = Router::new;
        (application, documents, empty(), empty(), empty())
    };
    let app = |r, k| routing::application_ingress(r, budget.clone(), k);
    let client_routes = routing::health_ingress(probes.client_routes())
        .merge(app(application, FrameKind::Ordinary))
        .merge(app(documents, FrameKind::Document))
        .merge(routing::stream_ingress(streams, budget.clone()))
        .merge(webhook_ingress::webhook_ingress(webhooks, budget.clone()))
        .merge(mcp);
    let client_routes =
        browser_ingress::protect_client_routes(client_routes, runtime.as_ref(), config, budget);
    let client_routes = match runtime {
        Some(runtime) => application::integration_trigger::layer(
            client_routes,
            runtime.integration_trigger.clone(),
        ),
        None => client_routes,
    };
    let operator_routes = routing::authority_ingress(
        routing::health_ingress(probes.operator_routes()),
        operator_authority,
    );
    (client_routes, operator_routes)
}
async fn serve_client(
    client: Server<Peer>,
    client_routes: Router,
    tls: Option<axum_server::tls_rustls::RustlsConfig>,
) -> std::io::Result<()> {
    let routes = client_routes.into_make_service_with_connect_info::<TransportOutput>();
    match tls {
        Some(tls) => {
            client
                .acceptor(RustlsAcceptor::new(tls).handshake_timeout(HANDSHAKE_TIMEOUT))
                .serve(routes)
                .await
        }
        None => client.serve(routes).await,
    }
}
fn migrate_probe(migrate: bool, probes: &Probes, postgres: sqlx::PgPool) {
    if migrate {
        tokio::spawn(run_startup_migration(probes.clone(), postgres));
    }
}
async fn run_startup_migration(probes: Probes, postgres: sqlx::PgPool) {
    let run = Store::migrate(&postgres, checklist_store_migrations::migrator());
    if matches!(timeout(Duration::from_secs(60), run).await, Ok(Ok(()))) {
        probes.finish_starting();
    } else {
        tracing::error!("startup migration did not complete");
    }
}
fn log_listening() {
    tracing::info!("server listening");
}
fn log_stopped() {
    tracing::info!("server stopped");
}
