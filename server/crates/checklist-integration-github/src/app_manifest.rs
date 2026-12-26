//! GitHub App manifest builder, registration URLs and install URLs (§7.1 #4).

use std::collections::BTreeMap;

use checklist_integration_core::SourceError;
use serde::{Deserialize, Serialize};

use crate::auth::GitHubAppCredential;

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
