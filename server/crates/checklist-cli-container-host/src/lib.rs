//! Nalgrove container host: admit an MCP shim from a named Fleet container.
//!
//! The root host service reads the shim's kernel identity from the host `/proc`,
//! checks that its parent is a configured Claude Code or Codex provider in the same
//! container, checks the stdio pipe holders and finds the provider's conversation ID.
//! One container is one trust domain (owner decision, 8 Dec 2026).

#[cfg(unix)]
pub mod admission;
#[cfg(target_os = "linux")]
mod broker;
#[cfg(unix)]
pub mod config;
#[cfg(target_os = "linux")]
pub use checklist_cli_capture::file_scopes::contained;
#[cfg(unix)]
pub mod container;
#[cfg(unix)]
pub mod conversation;
#[cfg(target_os = "linux")]
pub(crate) use checklist_cli_native_proof::gate;
#[cfg(target_os = "linux")]
mod journal;
#[cfg(target_os = "linux")]
mod machine;
#[cfg(unix)]
pub use checklist_cli_host::{passing, stdio};
#[cfg(unix)]
pub use checklist_cli_native_proof::procfs;
#[cfg(target_os = "linux")]
mod relay;
#[cfg(target_os = "linux")]
pub mod service;
pub mod shim;
#[cfg(any(target_os = "linux", all(unix, test)))]
pub mod staging;

pub use checklist_cli_container_relay::Refusal;
#[cfg(unix)]
pub(crate) use checklist_cli_container_relay::unavailable;

/// Load container-host config, open persisted enrollment stores, and serve both
/// the primary container-host socket and sibling integration stdin socket.
#[cfg(target_os = "linux")]
pub fn run_from_config(path: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
    let config = config::Config::load(path)?;
    let runtime = service::build_runtime()?;
    let issuers = config.issuers.iter().map(|issuer| issuer.name.as_str());
    let stores = std::sync::Arc::new(service::serving::Stores::open(
        std::path::Path::new(service::serving::STATE_ROOT),
        issuers,
        config.uid,
        runtime.handle(),
    ));
    let registry = stores.registry();
    service::run_on_runtime(runtime, config, registry, move |channel| {
        let stores = std::sync::Arc::clone(&stores);
        async move { stores.serve_async(channel).await }
    })?;
    Ok(())
}
