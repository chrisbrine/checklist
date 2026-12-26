//! Typed serde DTOs for Sentry Web API v0 responses.

pub(crate) mod event;
pub(crate) mod issue;

use serde::Deserialize;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

/// Response from `GET /api/0/` index endpoint exposing granted token scopes.
#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct SentryAuthIndex {
    #[serde(default)]
    pub(crate) auth: Option<SentryAuthInfo>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct SentryAuthInfo {
    #[serde(default)]
    pub(crate) scopes: Vec<String>,
}

/// Organization entry returned by `GET /api/0/organizations/`.
#[derive(Clone, Debug, Deserialize)]
pub(crate) struct SentryOrganization {
    pub(crate) slug: String,
    #[serde(default)]
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) links: Option<SentryOrgLinks>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct SentryOrgLinks {
    #[serde(default, rename = "regionUrl")]
    pub(crate) region_url: Option<String>,
}

/// Project entry returned by `GET /api/0/organizations/{org}/projects/`.
#[derive(Clone, Debug, Deserialize)]
pub(crate) struct SentryProject {
    pub(crate) id: String,
    pub(crate) slug: String,
    #[serde(default)]
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) platform: Option<String>,
}

/// Repository integration entry returned by `GET /api/0/organizations/{org}/repos/`.
#[derive(Clone, Debug, Deserialize)]
pub(crate) struct SentryRepository {
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) status: Option<String>,
}

/// Release entry returned by `GET /api/0/projects/{org}/{project}/releases/`.
#[derive(Clone, Debug, Deserialize)]
pub(crate) struct SentryReleaseSummary {
    pub(crate) version: String,
}

/// Parse a Sentry RFC 3339 timestamp with fallback to `fallback`.
pub(crate) fn parse_timestamp(raw: Option<&str>, fallback: OffsetDateTime) -> OffsetDateTime {
    raw.and_then(|value| OffsetDateTime::parse(value.trim(), &Rfc3339).ok())
        .unwrap_or(fallback)
}
