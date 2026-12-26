//! Edge-only Fleet vault secret resolution in memory (§7.1, §8.2).

use std::future::Future;
use std::pin::Pin;
use std::time::{Duration, Instant};

use checklist_integration_core::{SourceError, contains_raw_credential};
use reqwest::{Client, Url};
use serde::Deserialize;

use crate::client::{base_http_client_builder, parse_ca_pem_bundle, parse_internal_url};
use crate::config::{
    MAX_SECRET_FILE_BYTES, VaultClientConfig, read_private_file, read_public_pem_file,
};
use crate::credentials::SecretString;
use crate::egress::read_bounded_bytes;
use crate::error::KeyFileError;
use crate::logging::{EdgeAuditRecord, EdgeOperationLabel, EdgeRouteLabel, emit_audit_log};

const VAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const VAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_VAULT_RESPONSE_BYTES: u64 = 64 * 1024;
const MAX_SECRET_NAME_BYTES: usize = 128;

/// Boxed `Send` future returned by `VaultSecretResolver`.
pub type VaultFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Edge-side vault secret resolver trait (`FleetVaultClient` in production, mockable in tests).
pub trait VaultSecretResolver: Send + Sync {
    /// Resolve `secret_name` strictly in edge memory, mapping all failures to `VaultUnavailable`.
    fn resolve_secret<'a>(
        &'a self,
        secret_name: &'a str,
        correlation_id: &'a str,
    ) -> VaultFuture<'a, Result<SecretString, SourceError>>;
}

/// Validate a vault secret name before calling Fleet's secrets service (§7.1).
pub fn validate_vault_secret_name(name: &str) -> Result<(), SourceError> {
    if name.is_empty()
        || name.len() > MAX_SECRET_NAME_BYTES
        || name.contains("..")
        || contains_raw_credential(name)
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        return Err(SourceError::VaultUnavailable {
            message: "vault secret reference is invalid".to_owned(),
        });
    }
    Ok(())
}

/// HTTP client resolving secrets from Fleet's secrets service using the edge's own
/// machine identity token file and Fleet CA (§8.2).
pub struct FleetVaultClient {
    base_url: Url,
    client: Client,
    machine_token: SecretString,
}

#[derive(Deserialize)]
struct VaultSecretEnvelope {
    value: String,
}

impl FleetVaultClient {
    /// Construct a `FleetVaultClient` from validated config (enforcing mode-0600 token file
    /// and Fleet CA trust when configured).
    pub fn from_config(config: &VaultClientConfig) -> Result<Self, KeyFileError> {
        let base_url = parse_internal_url(&config.base_url, false)
            .map_err(|()| KeyFileError::InvalidFormat)?;
        let mut raw_token = read_private_file(&config.token_file, MAX_SECRET_FILE_BYTES)?;
        while matches!(raw_token.last(), Some(b'\n' | b'\r')) {
            raw_token.pop();
        }
        let token_text = String::from_utf8(raw_token).map_err(|_| KeyFileError::InvalidFormat)?;
        if token_text.is_empty() || token_text.chars().any(char::is_control) {
            return Err(KeyFileError::InvalidFormat);
        }
        let mut builder = base_http_client_builder(VAULT_CONNECT_TIMEOUT)
            .timeout(VAULT_REQUEST_TIMEOUT)
            .https_only(base_url.scheme() == "https");
        if let Some(ca_path) = &config.fleet_ca_file {
            let pem = read_public_pem_file(ca_path)?;
            let certs = parse_ca_pem_bundle(&pem).map_err(|()| KeyFileError::InvalidFormat)?;
            builder = builder.tls_certs_only(certs);
        }
        let client = builder.build().map_err(|_| KeyFileError::InvalidFormat)?;
        Ok(Self {
            base_url,
            client,
            machine_token: SecretString::new(token_text),
        })
    }

    async fn fetch_secret(
        &self,
        secret_name: &str,
        correlation_id: &str,
    ) -> Result<SecretString, SourceError> {
        let started = Instant::now();
        validate_vault_secret_name(secret_name)?;
        let mut url = self.base_url.clone();
        url.set_path(&format!(
            "{}/v1/secrets/{secret_name}",
            self.base_url.path().trim_end_matches('/')
        ));
        let response = self
            .client
            .get(url)
            .bearer_auth(self.machine_token.expose())
            .header("x-correlation-id", correlation_id)
            .send()
            .await
            .map_err(|_| vault_err(started, 503, correlation_id))?;
        let status = response.status().as_u16();
        if !response.status().is_success() {
            return Err(vault_err(started, status, correlation_id));
        }
        let mut body = read_bounded_bytes(response, MAX_VAULT_RESPONSE_BYTES)
            .await
            .map_err(|_| vault_err(started, 502, correlation_id))?;
        let bytes_len = body.len() as u64;
        let parsed: Result<VaultSecretEnvelope, _> = serde_json::from_slice(&body);
        crate::auth::zeroize_bytes(&mut body);
        let envelope = parsed.map_err(|_| vault_err(started, 502, correlation_id))?;
        if envelope.value.is_empty() {
            return Err(vault_err(started, 502, correlation_id));
        }
        emit_audit_log(&EdgeAuditRecord {
            route: EdgeRouteLabel::Execute,
            operation: EdgeOperationLabel::VaultResolve,
            provider_id: "none".to_owned(),
            status,
            duration_ms: started.elapsed().as_millis() as u64,
            bytes: bytes_len,
            reason_code: "ok",
            correlation_id: correlation_id.to_owned(),
        });
        Ok(SecretString::new(envelope.value))
    }
}

impl VaultSecretResolver for FleetVaultClient {
    fn resolve_secret<'a>(
        &'a self,
        secret_name: &'a str,
        correlation_id: &'a str,
    ) -> VaultFuture<'a, Result<SecretString, SourceError>> {
        Box::pin(async move { self.fetch_secret(secret_name, correlation_id).await })
    }
}

fn vault_err(started: Instant, status: u16, correlation_id: &str) -> SourceError {
    emit_audit_log(&EdgeAuditRecord {
        route: EdgeRouteLabel::Execute,
        operation: EdgeOperationLabel::VaultResolve,
        provider_id: "none".to_owned(),
        status,
        duration_ms: started.elapsed().as_millis() as u64,
        bytes: 0,
        reason_code: "vault_unavailable",
        correlation_id: correlation_id.to_owned(),
    });
    SourceError::VaultUnavailable {
        message: "vault secret could not be resolved".to_owned(),
    }
}
