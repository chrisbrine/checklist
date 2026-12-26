//! Environment configuration and edge client construction for `server_hook`.

use std::env;
use std::path::PathBuf;

use checklist_integration_edge::{
    BridgeSecret, EdgeClientConfig, IntegrationEdgeClient, MAX_SECRET_FILE_BYTES,
    read_private_file, read_public_pem_file,
};

use crate::error::RunnerError;

/// Environment variable pointing to the private `checklist-integration-edge` bridge URL.
pub const ENV_EDGE_URL: &str = "CHECKLIST_INTEGRATION_EDGE_URL";
/// Environment variable pointing to the mode-0600 shared bridge secret file.
pub const ENV_EDGE_SECRET_FILE: &str = "CHECKLIST_INTEGRATION_EDGE_SECRET_FILE";
/// Optional environment variable pointing to the Fleet internal CA PEM bundle.
pub const ENV_EDGE_CA_FILE: &str = "CHECKLIST_INTEGRATION_EDGE_CA_FILE";

/// Optional edge client configuration loaded from process environment variables.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct IntegrationRuntimeConfig {
    edge_url: String,
    bridge_secret_file: PathBuf,
    fleet_ca_file: Option<PathBuf>,
}

impl IntegrationRuntimeConfig {
    /// Load optional integration edge settings from `CHECKLIST_INTEGRATION_EDGE_*`.
    /// Returns `Ok(None)` when `CHECKLIST_INTEGRATION_EDGE_URL` is unset or empty.
    pub(super) fn from_env() -> Result<Option<Self>, RunnerError> {
        let Some(edge_url) =
            read_env_non_empty(ENV_EDGE_URL, "CHECKLIST_SERVER_INTEGRATION_EDGE_URL")
        else {
            return Ok(None);
        };
        let secret_path = read_env_non_empty(
            ENV_EDGE_SECRET_FILE,
            "CHECKLIST_SERVER_INTEGRATION_EDGE_SECRET_FILE",
        )
        .ok_or(RunnerError::InvalidInput(
            "CHECKLIST_INTEGRATION_EDGE_SECRET_FILE is required when edge URL is set",
        ))?;
        let fleet_ca_file = read_env_non_empty(
            ENV_EDGE_CA_FILE,
            "CHECKLIST_SERVER_INTEGRATION_EDGE_CA_FILE",
        )
        .map(PathBuf::from);
        Ok(Some(Self {
            edge_url,
            bridge_secret_file: PathBuf::from(secret_path),
            fleet_ca_file,
        }))
    }
}

pub(super) fn build_edge_client(
    cfg: &IntegrationRuntimeConfig,
) -> Result<IntegrationEdgeClient, RunnerError> {
    let secret_bytes = read_private_file(&cfg.bridge_secret_file, MAX_SECRET_FILE_BYTES)
        .map_err(|_| RunnerError::InvalidInput("invalid integration edge bridge secret file"))?;
    let trimmed = secret_bytes.trim_ascii().to_vec();
    let bridge_secret = BridgeSecret::from_bytes(trimmed)
        .map_err(|_| RunnerError::InvalidInput("integration edge bridge secret too short"))?;
    let mut client_cfg = EdgeClientConfig::new(&cfg.edge_url, bridge_secret);
    if let Some(ca_path) = &cfg.fleet_ca_file {
        let ca_pem = read_public_pem_file(ca_path)
            .map_err(|_| RunnerError::InvalidInput("invalid integration edge CA PEM file"))?;
        client_cfg.fleet_ca_pem = Some(ca_pem);
    }
    Ok(IntegrationEdgeClient::new(client_cfg)?)
}

fn read_env_non_empty(primary_key: &str, fallback_key: &str) -> Option<String> {
    env::var(primary_key)
        .ok()
        .or_else(|| env::var(fallback_key).ok())
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}
