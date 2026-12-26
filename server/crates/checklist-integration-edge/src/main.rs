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
    if let Some(url) = args.probe_health.as_deref() {
        return finish(run_health_probe(&args, url).await, "probe failed");
    }
    init_subscriber();
    finish(run_server(&args).await, "exited")
}

fn finish(res: Result<(), String>, label: &str) -> ExitCode {
    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("checklist-integration-edge {label}: {msg}");
            ExitCode::FAILURE
        }
    }
}

async fn run_health_probe(args: &CliArgs, target_url: &str) -> Result<(), String> {
    let path = args
        .bridge_secret_file
        .as_deref()
        .ok_or_else(|| "--bridge-secret-file is required for --probe-health".to_owned())?;
    let secret = BridgeSecret::load_file(path).map_err(|e| e.to_string())?;
    let mut cfg = EdgeClientConfig::new(target_url, secret);
    cfg.fleet_ca_pem = load_opt_pem(args.fleet_ca_file.as_deref())?;
    let health = IntegrationEdgeClient::new(cfg)
        .map_err(|e| e.to_string())?
        .health()
        .await
        .map_err(|e| e.to_string())?;
    if !health.ready {
        return Err("edge is draining".to_owned());
    }
    Ok(())
}

async fn run_server(args: &CliArgs) -> Result<(), String> {
    let cfg = EdgeConfig::from_cli(args).map_err(str::to_owned)?;
    let tls = match &cfg.tls {
        Some(p) => Some(load_tls_config(p).await.map_err(|e| e.to_string())?),
        None => None,
    };
    let svc = build_edge_service(&cfg)?;
    let listener = TcpListener::bind(cfg.listen)
        .map_err(|_| "failed to bind integration edge listener".to_owned())?;
    let handle = Handle::<SocketAddr>::new();
    spawn_shutdown_watcher(Arc::clone(&svc), handle.clone());
    tracing::info!(target: "checklist_integration_edge::lifecycle", "integration edge listening");
    serve_edge(listener, tls, svc, handle)
        .await
        .map_err(|_| "integration edge listener exited with error".to_owned())
}

fn load_opt_pem(path: Option<&std::path::Path>) -> Result<Option<Vec<u8>>, String> {
    path.map(read_public_pem_file)
        .transpose()
        .map_err(|e| e.to_string())
}

fn build_edge_service(cfg: &EdgeConfig) -> Result<Arc<EdgeService>, String> {
    let key_ring =
        IntegrationKeyRing::load_file(&cfg.integration_key_file).map_err(|e| e.to_string())?;
    let bridge_secret =
        BridgeSecret::load_file(&cfg.bridge_secret_file).map_err(|e| e.to_string())?;
    let public_ca_pem = load_opt_pem(cfg.public_ca_bundle_file.as_deref())?;
    let fleet_ca_pem = load_opt_pem(cfg.fleet_ca_file.as_deref())?;
    let vault: Option<Arc<dyn VaultSecretResolver>> = cfg
        .vault
        .as_ref()
        .map(|v| FleetVaultClient::from_config(v).map(|c| Arc::new(c) as _))
        .transpose()
        .map_err(|e| e.to_string())?;
    let egress = EgressHttpClient::new(EgressConfig {
        public_ca_pem,
        fleet_ca_pem: fleet_ca_pem.clone(),
        pinned_gitea: cfg.pinned_gitea.clone(),
        dns_lookup: None,
    })
    .map(Arc::new)
    .map_err(|e| e.to_string())?;
    let registry = Arc::new(IntegrationProviderRegistry::builder().build());
    let rate_limiter = Arc::new(RateLimitScheduler::from_registry(&registry));
    EdgeService::new(EdgeServiceParts {
        server_id: cfg.server_id,
        store_incarnation: cfg.store_incarnation,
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
    .map_err(|e| e.safe_message().to_owned())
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
