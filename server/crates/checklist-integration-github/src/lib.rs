//! GitHub REST API (`2022-11-28`) integration adapter (`docs/external-integrations.md`, `CL-752`).
//!
//! Implements `checklist_integration_core::IssueSource` for GitHub issues with GitHub App
//! manifest/JWT installation tokens, fine-grained PAT fallback, conditional ETag paging,
//! strict PR exclusion, attachments, issue-form/label mapping and marker-idempotent actions.

mod actions;
mod app_manifest;
mod attachments;
mod auth;
mod http;
mod intake;
mod manifest;
mod mapping;
mod source;
mod wire;

pub use app_manifest::{
    EncodedGitHubAppConversion, GitHubAppConversionResult, GitHubAppHookAttributes,
    GitHubAppManifest, GitHubAppManifestRequest, app_install_url, build_app_manifest,
    convert_app_manifest_code, encode_app_conversion_payload, manifest_registration_url,
};
pub use auth::{GitHubAppCredential, mint_app_jwt};
pub use manifest::{
    GITHUB_API_VERSION, GITHUB_DEFAULT_API_BASE_URL, GITHUB_PROVIDER_ID, github_manifest,
};
pub use source::{GitHubClientConfig, GitHubIssueSource};
