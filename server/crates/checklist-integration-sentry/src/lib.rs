//! Sentry (`sentry.io`) API v0 adapter implementing `checklist_integration_core::IssueSource`
//! (`docs/external-integrations.md` §1.3, §4, §6; ticket `CL-753`).

mod adapter;
mod api;
mod config;
mod http;
mod manifest;
mod mapping;
mod render;

pub use adapter::SentryIssueSource;
pub use config::SentryConfig;
pub use manifest::sentry_manifest;
