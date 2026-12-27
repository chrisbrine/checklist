//! GitHub App manifest builder, registration URLs and install URLs (§7.1 #4).

use std::collections::BTreeMap;
use std::sync::atomic::{Ordering, compiler_fence};

use checklist_integration_core::{EdgeRequestContext, SourceError};
use reqwest::Method;
use serde::{Deserialize, Serialize};

use crate::auth::GitHubAppCredential;
use crate::http::{ApiRequest, GitHubHttpClient, NotFoundKind};
use crate::source::GitHubIssueSource;
use crate::wire::GhAppConversionResponse;

/// Inputs required to construct a GitHub App registration manifest for the loopback flow.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct GitHubAppManifestRequest {
    pub app_name: String,
    pub homepage_url: String,
    pub redirect_url: String,
}

/// Webhook attributes block in a GitHub App manifest (disabled: Checklist uses no GitHub webhooks).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct GitHubAppHookAttributes {
    pub active: bool,
}

/// JSON payload submitted to GitHub's App Manifest registration endpoint (§7.1 #4).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct GitHubAppManifest {
    pub name: String,
    pub url: String,
    pub redirect_url: String,
    pub public: bool,
    pub default_permissions: BTreeMap<String, String>,
    pub default_events: Vec<String>,
    pub hook_attributes: GitHubAppHookAttributes,
}

/// Result returned after converting a GitHub App manifest callback `code` (§7.1 #4).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GitHubAppConversionResult {
    pub credential: GitHubAppCredential,
    pub app_slug: String,
    pub app_name: String,
    pub install_url: String,
    pub html_url: String,
}

/// Encoded GitHub App manifest conversion payload ready for encrypted credential staging.
pub struct EncodedGitHubAppConversion {
    pub secret_json: String,
    pub account_display: Option<String>,
    pub install_url: Option<String>,
}

/// Convert a GitHub `/app-manifests/{code}/conversions` JSON object into a serialized
/// `GitHubAppCredential` payload when numeric `id` and non-empty `pem` are present,
/// scrubbing the raw `pem` from `payload`. Returns `Ok(None)` for non-GitHub-App shapes.
pub fn encode_app_conversion_payload(
    payload: &mut serde_json::Value,
) -> Result<Option<EncodedGitHubAppConversion>, SourceError> {
    let Some(map) = payload.as_object_mut() else {
        return Ok(None);
    };
    let Some(app_id) = map
        .get("id")
        .and_then(serde_json::Value::as_u64)
        .filter(|&id| id > 0)
    else {
        return Ok(None);
    };
    let Some(serde_json::Value::String(pem_val)) = map.get_mut("pem") else {
        return Ok(None);
    };
    if pem_val.is_empty() {
        return Ok(None);
    }
    let private_key_pem = std::mem::take(pem_val);
    let slug = map
        .get("slug")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let name = map
        .get("name")
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let cred = GitHubAppCredential {
        app_id,
        private_key_pem,
        installation_id: None,
        app_slug: slug.clone(),
        account_login: None,
    };
    let encoded = serde_json::to_string(&cred);
    let mut raw_pem = cred.private_key_pem.into_bytes();
    zeroize_bytes(&mut raw_pem);
    let secret_json = encoded.map_err(|err| SourceError::ProviderUnreachable {
        status: None,
        message: format!("failed encoding GitHub App credential: {err}"),
    })?;
    let install_url = slug.as_deref().map(app_install_url);
    Ok(Some(EncodedGitHubAppConversion {
        secret_json,
        account_display: slug.or(name),
        install_url,
    }))
}

fn zeroize_bytes(bytes: &mut [u8]) {
    for byte in bytes {
        // SAFETY: `byte` is a valid, aligned, exclusively borrowed mutable reference.
        unsafe { std::ptr::write_volatile(byte, 0) };
    }
    compiler_fence(Ordering::SeqCst);
}

/// Build the GitHub App manifest with `issues: write`, `metadata: read`, and webhooks disabled.
pub fn build_app_manifest(
    request: &GitHubAppManifestRequest,
) -> Result<GitHubAppManifest, SourceError> {
    let name = request.app_name.trim();
    if name.is_empty() || name.len() > 34 {
        return Err(SourceError::InvalidInput {
            field: "app_name",
            message: "GitHub App name must be 1..=34 characters".to_owned(),
        });
    }
    let homepage = request.homepage_url.trim();
    if !homepage.starts_with("https://") {
        return Err(SourceError::InvalidInput {
            field: "homepage_url",
            message: "GitHub App homepage_url must start with https://".to_owned(),
        });
    }
    let redirect = request.redirect_url.trim();
    if !is_valid_loopback_redirect(redirect) {
        return Err(SourceError::InvalidInput {
            field: "redirect_url",
            message: "GitHub App redirect_url must be an http://127.0.0.1:<port>/... loopback URL"
                .to_owned(),
        });
    }
    let default_permissions = BTreeMap::from([
        ("issues".to_owned(), "write".to_owned()),
        ("metadata".to_owned(), "read".to_owned()),
    ]);
    Ok(GitHubAppManifest {
        name: name.to_owned(),
        url: homepage.to_owned(),
        redirect_url: redirect.to_owned(),
        public: false,
        default_permissions,
        default_events: Vec::new(),
        hook_attributes: GitHubAppHookAttributes { active: false },
    })
}

/// Build the GitHub App manifest registration URL (personal account or organization).
pub fn manifest_registration_url(organization: Option<&str>) -> Result<String, SourceError> {
    let Some(org) = organization.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok("https://github.com/settings/apps/new".to_owned());
    };
    if !is_valid_github_slug(org) {
        return Err(SourceError::InvalidInput {
            field: "organization",
            message: "invalid GitHub organization slug".to_owned(),
        });
    }
    Ok(format!(
        "https://github.com/organizations/{org}/settings/apps/new"
    ))
}

/// Build the installation URL for a created GitHub App slug.
pub fn app_install_url(app_slug: &str) -> String {
    let slug = app_slug.trim();
    if is_valid_github_slug(slug) {
        format!("https://github.com/apps/{slug}/installations/new")
    } else {
        "https://github.com/settings/installations".to_owned()
    }
}

/// Exchange a GitHub App manifest callback `code` for App credentials and install URL (§7.1 #4).
pub async fn convert_app_manifest_code(
    source: &GitHubIssueSource,
    ctx: &EdgeRequestContext,
    code: &str,
) -> Result<GitHubAppConversionResult, SourceError> {
    let trimmed = code.trim();
    let valid_code = !trimmed.is_empty()
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if !valid_code {
        return Err(SourceError::InvalidInput {
            field: "code",
            message: "invalid GitHub App manifest conversion code".to_owned(),
        });
    }
    let resp = source
        .http_client()
        .send_api(
            ctx,
            ApiRequest {
                method: Method::POST,
                path_and_query: format!("/app-manifests/{trimmed}/conversions"),
                bearer_token: None,
                if_none_match: None,
                json_body: Some(b"{}".to_vec()),
                not_found: NotFoundKind::Installation,
            },
        )
        .await?;
    let converted: GhAppConversionResponse = GitHubHttpClient::parse_json(&resp.body)?;
    let install_url = app_install_url(&converted.slug);
    let credential = GitHubAppCredential {
        app_id: converted.id,
        private_key_pem: converted.pem,
        installation_id: None,
        app_slug: Some(converted.slug.clone()),
        account_login: None,
    };
    Ok(GitHubAppConversionResult {
        credential,
        app_slug: converted.slug,
        app_name: converted.name,
        install_url,
        html_url: converted.html_url,
    })
}

fn is_valid_loopback_redirect(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://127.0.0.1:") else {
        return false;
    };
    if url.chars().any(|ch| ch.is_control() || ch.is_whitespace()) {
        return false;
    }
    let Some((port_str, path)) = rest.split_once('/') else {
        return false;
    };
    let port_ok = !port_str.is_empty()
        && !port_str.starts_with('0')
        && port_str.parse::<u16>().is_ok_and(|port| port >= 1024);
    port_ok && !path.is_empty()
}

fn is_valid_github_slug(slug: &str) -> bool {
    let bytes = slug.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 64
        && bytes[0] != b'-'
        && bytes[bytes.len() - 1] != b'-'
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_')
}
