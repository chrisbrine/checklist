//! Gitea REST API `/api/v1` integration adapter (`docs/external-integrations.md`, `CL-754`).
//!
//! Implements `checklist_integration_core::IssueSource` for configurable Gitea instances
//! (including Fleet's private Gitea over Fleet CA) with strict pull-request exclusion,
//! issue assets/comments/timeline intake, marker-idempotent actions, and constant-time
//! `X-Gitea-Signature` HMAC-SHA256 webhook nudge verification.

mod actions;
mod attachments;
mod config;
pub mod git_remote;
mod http;
mod intake;
mod manifest;
mod normalize;
mod source;
mod webhook;
mod wire;

pub use config::GiteaClientConfig;
pub use manifest::{GITEA_API_VERSION_PIN, GITEA_PROVIDER_ID, gitea_manifest};
pub use source::GiteaIssueSource;
pub use webhook::{
    GITEA_DELIVERY_HEADER, GITEA_EVENT_HEADER, GITEA_SIGNATURE_HEADER,
    verify_gitea_webhook_signature,
};
