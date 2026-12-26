//! Owner-signed non-journaled App manifest start (`POST /v1/integrations/app-flow/start`, §7.1 #4).

use axum::http::HeaderMap;
use checklist_integration_core::{SetupMethodKind, SourceError};
use checklist_integration_github::{
    GITHUB_PROVIDER_ID, GitHubAppManifestRequest, build_app_manifest, manifest_registration_url,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::IntegrationApiService;
use crate::auth::require_owner_audience;
use crate::error::{ApiError, ApiRes, bad, bad_req};
use crate::sanitize::reject_raw_credentials_in_json;
use crate::staging::verify_owner_ephemeral_proof;

pub const APP_FLOW_START_METHOD: &str = "integration_app_flow_start";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AppFlowStartInput {
    provider_id: String,
    redirect_url: String,
    organization: Option<String>,
    state: Option<String>,
    app_name: Option<String>,
    homepage_url: Option<String>,
}

pub(crate) async fn start_app_flow(
    svc: &IntegrationApiService,
    access: &str,
    headers: &HeaderMap,
    raw_body: Value,
) -> ApiRes {
    require_owner_audience(access)?;
    reject_raw_credentials_in_json(&raw_body)?;
    verify_owner_ephemeral_proof(svc, access, headers, APP_FLOW_START_METHOD, &raw_body).await?;
    let input: AppFlowStartInput =
        serde_json::from_value(raw_body).map_err(|_| bad_req("invalid app-flow payload"))?;
    require_github_app_flow(svc, &input.provider_id)?;
    let app_name = trimmed_or(input.app_name.as_deref(), "Checklist Issues");
    let homepage_url = trimmed_or(input.homepage_url.as_deref(), "https://github.com/apps");
    let manifest_url = manifest_registration_url(input.organization.as_deref()).map_err(map_err)?;
    let built = build_app_manifest(&GitHubAppManifestRequest {
        app_name: app_name.clone(),
        homepage_url,
        redirect_url: input.redirect_url,
    })
    .map_err(map_err)?;
    let manifest_json =
        serde_json::to_string(&built).map_err(|_| bad_req("manifest serialize failed"))?;
    let mut out = json!({
        "manifest_url": manifest_url,
        "manifest_json": manifest_json,
        "app_name": app_name,
    });
    if let Some(st) = input.state {
        out["state"] = json!(st);
    }
    Ok(out)
}

fn require_github_app_flow(svc: &IntegrationApiService, provider_id: &str) -> ApiRes<()> {
    let m = svc
        .registry
        .require_enabled(provider_id)
        .map_err(|_| bad("provider_id", "unknown provider"))?;
    let supported = m.id == GITHUB_PROVIDER_ID
        && m.setup_methods
            .iter()
            .any(|s| s.kind == SetupMethodKind::AppFlow);
    if !supported {
        return Err(bad(
            "provider_id",
            "provider does not support app-flow setup",
        ));
    }
    Ok(())
}

fn trimmed_or(raw: Option<&str>, fallback: &str) -> String {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback)
        .to_owned()
}

fn map_err(err: SourceError) -> ApiError {
    match err {
        SourceError::InvalidInput { field, message } => bad(field, message),
        other => bad_req(other.to_string()),
    }
}
