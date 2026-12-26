//! Dedicated `checklist-integration-edge` executable holding external integration
//! credentials and performing all outbound external HTTP calls (§7–§8).

use std::collections::BTreeMap;
use std::net::{SocketAddr, TcpListener};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use axum_server::Handle;
use checklist_integration_core::IntegrationProviderRegistry;
use checklist_integration_edge::{
    BridgeSecret, CliArgs, EdgeClientConfig, EdgeConfig, EdgeService, EdgeServiceParts,
    EgressConfig, EgressHttpClient, FleetVaultClient, IntegrationEdgeClient, IntegrationKeyRing,
    RateLimitScheduler, VaultSecretResolver, init_subscriber, load_tls_config,
    read_public_pem_file, serve_edge,
};
use clap::Parser;

#[cfg(all(not(test), target_os = "linux"))]
#[global_allocator]
static ALLOCATOR: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

#[tokio::main]
async fn main() -> ExitCode {
    let args = CliArgs::parse();
    if args.version {
        println!("checklist-integration-edge {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    if let Some(target_url) = args.probe_health.as_deref() {
        return run_probe_exit(&args, target_url).await;
    }
    init_subscriber();
    match run_server(&args).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("checklist-integration-edge: {msg}");
            ExitCode::FAILURE
        }
    }
}

async fn run_probe_exit(args: &CliArgs, target_url: &str) -> ExitCode {
    match run_health_probe(args, target_url).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("checklist-integration-edge probe failed: {msg}");
            ExitCode::FAILURE
        }
    }
}

async fn run_health_probe(args: &CliArgs, target_url: &str) -> Result<(), String> {
    let secret_path = args
        .bridge_secret_file
        .as_deref()
        .ok_or_else(|| "--bridge-secret-file is required for --probe-health".to_owned())?;
    let bridge_secret = BridgeSecret::load_file(secret_path).map_err(|err| err.to_string())?;
    let mut cfg = EdgeClientConfig::new(target_url, bridge_secret);
    if let Some(ca_path) = args.fleet_ca_file.as_deref() {
        cfg.fleet_ca_pem = Some(read_public_pem_file(ca_path).map_err(|err| err.to_string())?);
    }
    let client = IntegrationEdgeClient::new(cfg).map_err(|err| err.to_string())?;
    let health = client.health().await.map_err(|err| err.to_string())?;
    if !health.ready {
        return Err("edge is draining".to_owned());
    }
    Ok(())
}

async fn run_server(args: &CliArgs) -> Result<(), String> {
    let config = EdgeConfig::from_cli(args).map_err(str::to_owned)?;
    let tls = match &config.tls {
        Some(paths) => Some(
            load_tls_config(paths)
                .await
                .map_err(|err| err.to_string())?,
        ),
        None => None,
    };
    let service = build_edge_service(&config)?;
    let listener = TcpListener::bind(config.listen)
        .map_err(|_| "failed to bind integration edge listener".to_owned())?;
    let handle = Handle::<SocketAddr>::new();
    spawn_shutdown_watcher(Arc::clone(&service), handle.clone());
    tracing::info!(
        target: "checklist_integration_edge::lifecycle",
        "integration edge listening"
    );
    serve_edge(listener, tls, service, handle)
        .await
        .map_err(|_| "integration edge listener exited with error".to_owned())
}

fn load_opt_pem(path: Option<&std::path::Path>) -> Result<Option<Vec<u8>>, String> {
    path.map(read_public_pem_file)
        .transpose()
        .map_err(|err| err.to_string())
}

fn build_edge_service(config: &EdgeConfig) -> Result<Arc<EdgeService>, String> {
    let key_ring = IntegrationKeyRing::load_file(&config.integration_key_file)
        .map_err(|err| err.to_string())?;
    let bridge_secret =
        BridgeSecret::load_file(&config.bridge_secret_file).map_err(|err| err.to_string())?;
    let public_ca_pem = load_opt_pem(config.public_ca_bundle_file.as_deref())?;
    let fleet_ca_pem = load_opt_pem(config.fleet_ca_file.as_deref())?;
    let vault: Option<Arc<dyn VaultSecretResolver>> = config
        .vault
        .as_ref()
        .map(|cfg| FleetVaultClient::from_config(cfg).map(|c| Arc::new(c) as _))
        .transpose()
        .map_err(|err| err.to_string())?;
    let egress = Arc::new(
        EgressHttpClient::new(EgressConfig {
            public_ca_pem,
            fleet_ca_pem: fleet_ca_pem.clone(),
            pinned_gitea: config.pinned_gitea.clone(),
            dns_lookup: None,
        })
        .map_err(|err| err.to_string())?,
    );
    let registry = Arc::new(IntegrationProviderRegistry::builder().build());
    let rate_limiter = Arc::new(RateLimitScheduler::from_registry(&registry));
    EdgeService::new(EdgeServiceParts {
        server_id: config.server_id,
        store_incarnation: config.store_incarnation,
        key_ring,
        bridge_secret,
        registry,
        egress,
        rate_limiter,
        vault,
        app_flow_exchangers: BTreeMap::new(),
        internal_ca_pem: fleet_ca_pem,
    })
    .map(Arc::new)
    .map_err(|err| err.safe_message().to_owned())
}

fn spawn_shutdown_watcher(service: Arc<EdgeService>, handle: Handle<SocketAddr>) {
    tokio::spawn(async move {
        wait_for_shutdown_signal().await;
        service.start_draining();
        handle.graceful_shutdown(Some(SHUTDOWN_GRACE));
    });
}

async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut term) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = term.recv() => {}
                _ = tokio::signal::ctrl_c() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}
