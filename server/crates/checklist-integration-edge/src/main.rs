//! Dedicated `checklist-integration-edge` executable holding external integration
//! credentials and performing all outbound external HTTP calls (§7–§8).

use std::net::{SocketAddr, TcpListener};
use std::{collections::BTreeMap, path::Path, process::ExitCode, sync::Arc, time::Duration};

use axum_server::Handle;
use checklist_integration_core::{CredentialKind, IntegrationProviderRegistry, IssueSource};
use checklist_integration_edge as edge;
use checklist_integration_gitea::GiteaIssueSource;
use checklist_integration_github::{
    GITHUB_DEFAULT_API_BASE_URL, GITHUB_PROVIDER_ID, GitHubIssueSource,
};
use checklist_integration_sentry::SentryIssueSource;
use clap::Parser;

#[cfg(test)]
mod main_test_support;
#[cfg(test)]
mod main_tests;

#[cfg(all(not(test), target_os = "linux"))]
#[global_allocator]
static ALLOCATOR: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

#[tokio::main]
async fn main() -> ExitCode {
    let args = edge::CliArgs::parse();
    if args.version {
        println!("checklist-integration-edge {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    if let Some(url) = args.probe_health.as_deref() {
        return finish(run_health_probe(&args, url).await, "probe failed");
    }
    edge::init_subscriber();
    finish(run_server(&args).await, "exited")
}

fn finish(res: Result<(), String>, label: &str) -> ExitCode {
    if let Err(msg) = res {
        eprintln!("checklist-integration-edge {label}: {msg}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn str_err<E: std::fmt::Display>(err: E) -> String {
    err.to_string()
}

fn load_opt_pem(path: Option<&Path>) -> Result<Option<Vec<u8>>, String> {
    path.map(edge::read_public_pem_file)
        .transpose()
        .map_err(str_err)
}

async fn run_health_probe(args: &edge::CliArgs, target_url: &str) -> Result<(), String> {
    let path = args
        .bridge_secret_file
        .as_deref()
        .ok_or("--bridge-secret-file is required for --probe-health")?;
    let mut cfg = edge::EdgeClientConfig::new(
        target_url,
        edge::BridgeSecret::load_file(path).map_err(str_err)?,
    );
    cfg.fleet_ca_pem = load_opt_pem(args.fleet_ca_file.as_deref())?;
    let h = edge::IntegrationEdgeClient::new(cfg)
        .map_err(str_err)?
        .health()
        .await
        .map_err(str_err)?;
    h.ready
        .then_some(())
        .ok_or_else(|| "edge is draining".into())
}

async fn run_server(args: &edge::CliArgs) -> Result<(), String> {
    let cfg = edge::EdgeConfig::from_cli(args).map_err(str::to_owned)?;
    let tls = match &cfg.tls {
        Some(p) => Some(edge::load_tls_config(p).await.map_err(str_err)?),
        None => None,
    };
    let svc = build_edge_service(&cfg)?;
    let listener = TcpListener::bind(cfg.listen)
        .map_err(|_| "failed to bind integration edge listener".to_owned())?;
    let handle = Handle::<SocketAddr>::new();
    spawn_shutdown_watcher(Arc::clone(&svc), handle.clone());
    tracing::info!(target: "checklist_integration_edge::lifecycle", "integration edge listening");
    edge::serve_edge(listener, tls, svc, handle)
        .await
        .map_err(|_| "integration edge listener exited with error".to_owned())
}

fn build_edge_service(cfg: &edge::EdgeConfig) -> Result<Arc<edge::EdgeService>, String> {
    let key_ring =
        edge::IntegrationKeyRing::load_file(&cfg.integration_key_file).map_err(str_err)?;
    let bridge_secret = edge::BridgeSecret::load_file(&cfg.bridge_secret_file).map_err(str_err)?;
    let public_ca = load_opt_pem(cfg.public_ca_bundle_file.as_deref())?;
    let fleet_ca = load_opt_pem(cfg.fleet_ca_file.as_deref())?;
    let vault: Option<Arc<dyn edge::VaultSecretResolver>> = cfg
        .vault
        .as_ref()
        .map(|v| edge::FleetVaultClient::from_config(v).map(|c| Arc::new(c) as _))
        .transpose()
        .map_err(str_err)?;
    let egress = edge::EgressHttpClient::new(edge::EgressConfig {
        public_ca_pem: public_ca.clone(),
        fleet_ca_pem: fleet_ca.clone(),
        pinned_gitea: cfg.pinned_gitea.clone(),
        dns_lookup: None,
    })
    .map(Arc::new)
    .map_err(str_err)?;
    let registry = build_registry(&egress, &public_ca, &fleet_ca, &cfg.pinned_gitea)?;
    let rate_limiter = Arc::new(edge::RateLimitScheduler::from_registry(&registry));
    let url = format!("{GITHUB_DEFAULT_API_BASE_URL}/app-manifests/{{code}}/conversions");
    let gh = edge::JsonAppFlowExchanger::new(
        url,
        CredentialKind::GithubAppInstallation,
        "api.github.com",
    );
    edge::EdgeService::new(edge::EdgeServiceParts {
        server_id: cfg.server_id,
        store_incarnation: cfg.store_incarnation,
        key_ring,
        bridge_secret,
        registry,
        egress,
        rate_limiter,
        vault,
        app_flow_exchangers: BTreeMap::from([(GITHUB_PROVIDER_ID.to_owned(), Arc::new(gh) as _)]),
        internal_ca_pem: fleet_ca,
    })
    .map(Arc::new)
    .map_err(|e| e.safe_message().to_owned())
}

fn build_registry(
    egress: &edge::EgressHttpClient,
    pub_ca: &Option<Vec<u8>>,
    fleet_ca: &Option<Vec<u8>>,
    pinned: &Option<edge::PinnedGiteaTarget>,
) -> Result<Arc<IntegrationProviderRegistry>, String> {
    let pub_client = egress.public_adapter_client();
    let gt_client = match pinned {
        Some(p) => {
            let ca = fleet_ca.as_deref().or(pub_ca.as_deref());
            edge::EgressHttpClient::build_pinned_gitea_client(p, ca).map_err(str_err)?
        }
        None => pub_client.clone(),
    };
    let gt = GiteaIssueSource::with_client(Default::default(), gt_client);
    let gh = GitHubIssueSource::with_client(Default::default(), pub_client.clone());
    let sn = SentryIssueSource::with_client(Default::default(), pub_client);
    let mut b = IntegrationProviderRegistry::builder();
    for s in [
        Arc::new(gt) as Arc<dyn IssueSource>,
        Arc::new(gh),
        Arc::new(sn),
    ] {
        b = b.register_source(s).map_err(str_err)?;
    }
    Ok(Arc::new(b.build()))
}

fn spawn_shutdown_watcher(service: Arc<edge::EdgeService>, handle: Handle<SocketAddr>) {
    tokio::spawn(async move {
        #[cfg(unix)]
        if let Ok(mut t) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            tokio::select! { _ = t.recv() => {}, _ = tokio::signal::ctrl_c() => {} }
        } else {
            let _ = tokio::signal::ctrl_c().await;
        }
        #[cfg(not(unix))]
        let _ = tokio::signal::ctrl_c().await;
        service.start_draining();
        handle.graceful_shutdown(Some(SHUTDOWN_GRACE));
    });
}
