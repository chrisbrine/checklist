//! Serde wire structs for GitHub REST API (`2022-11-28`) responses.

use std::collections::BTreeMap;

use checklist_integration_core::{ExternalActor, SourceError};
use serde::Deserialize;
use serde_json::Value;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct GhUser {
    pub(crate) login: String,
    #[serde(default)]
    pub(crate) name: Option<String>,
    #[serde(default, rename = "type")]
    pub(crate) account_type: Option<String>,
}

impl GhUser {
    pub(crate) fn into_actor(self) -> ExternalActor {
        let is_bot = self
            .account_type
            .as_deref()
            .is_some_and(|t| t.eq_ignore_ascii_case("bot"))
            || self.login.ends_with("[bot]");
        ExternalActor {
            handle: self.login,
            display_name: self.name,
            is_bot,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct GhRepo {
    pub(crate) id: u64,
    pub(crate) full_name: String,
    #[serde(default)]
    pub(crate) private: bool,
    #[serde(default)]
    pub(crate) visibility: Option<String>,
    #[serde(default)]
    pub(crate) html_url: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct GhInstallationReposResponse {
    #[serde(default)]
    pub(crate) repositories: Vec<GhRepo>,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct GhLabel {
    pub(crate) name: String,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct GhMilestone {
    pub(crate) title: String,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct GhIssueType {
    pub(crate) name: String,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct GhReactions {
    #[serde(default)]
    pub(crate) total_count: u64,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct GhIssue {
    pub(crate) id: u64,
    pub(crate) number: u64,
    pub(crate) html_url: String,
    #[serde(default)]
    pub(crate) repository_url: Option<String>,
    pub(crate) title: String,
    #[serde(default)]
    pub(crate) body: Option<String>,
    pub(crate) state: String,
    #[serde(default)]
    pub(crate) state_reason: Option<String>,
    #[serde(default)]
    pub(crate) locked: bool,
    #[serde(default)]
    pub(crate) user: Option<GhUser>,
    #[serde(default)]
    pub(crate) assignees: Vec<GhUser>,
    #[serde(default)]
    pub(crate) labels: Vec<GhLabel>,
    #[serde(default)]
    pub(crate) milestone: Option<GhMilestone>,
    #[serde(default, rename = "type")]
    pub(crate) issue_type: Option<GhIssueType>,
    #[serde(default)]
    pub(crate) comments: Option<u64>,
    #[serde(default)]
    pub(crate) reactions: Option<GhReactions>,
    pub(crate) created_at: String,
    pub(crate) updated_at: String,
    #[serde(default)]
    pub(crate) pull_request: Option<Value>,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct GhComment {
    pub(crate) id: u64,
    #[serde(default)]
    pub(crate) user: Option<GhUser>,
    #[serde(default)]
    pub(crate) body: Option<String>,
    pub(crate) created_at: String,
    #[serde(default)]
    pub(crate) updated_at: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct GhTimelineSourceIssue {
    #[serde(default)]
    pub(crate) number: Option<u64>,
    #[serde(default)]
    pub(crate) html_url: Option<String>,
    #[serde(default)]
    pub(crate) repository: Option<GhRepo>,
    #[serde(default)]
    pub(crate) pull_request: Option<Value>,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct GhTimelineSource {
    #[serde(default)]
    pub(crate) issue: Option<GhTimelineSourceIssue>,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct GhTimelineEvent {
    #[serde(default)]
    pub(crate) event: Option<String>,
    #[serde(default)]
    pub(crate) created_at: Option<String>,
    #[serde(default)]
    pub(crate) actor: Option<GhUser>,
    #[serde(default)]
    pub(crate) source: Option<GhTimelineSource>,
    #[serde(default)]
    pub(crate) commit_id: Option<String>,
    #[serde(default)]
    pub(crate) commit_url: Option<String>,
    #[serde(default)]
    pub(crate) html_url: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct GhSubIssue {
    pub(crate) number: u64,
    pub(crate) html_url: String,
    #[serde(default)]
    pub(crate) repository_url: Option<String>,
    #[serde(default)]
    pub(crate) user: Option<GhUser>,
    #[serde(default)]
    pub(crate) created_at: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct GhInstallation {
    pub(crate) id: u64,
    #[serde(default)]
    pub(crate) account: Option<GhUser>,
    #[serde(default)]
    pub(crate) permissions: BTreeMap<String, String>,
    #[serde(default)]
    pub(crate) app_slug: Option<String>,
    #[serde(default)]
    pub(crate) suspended_at: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct GhAccessTokenResponse {
    pub(crate) token: String,
    pub(crate) expires_at: String,
    #[serde(default)]
    pub(crate) permissions: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct GhAppConversionResponse {
    pub(crate) id: u64,
    pub(crate) slug: String,
    pub(crate) name: String,
    pub(crate) pem: String,
    pub(crate) html_url: String,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct GhErrorPayload {
    #[serde(default)]
    pub(crate) message: Option<String>,
}

pub(crate) fn parse_rfc3339(raw: &str, field: &'static str) -> Result<OffsetDateTime, SourceError> {
    OffsetDateTime::parse(raw.trim(), &Rfc3339).map_err(|err| SourceError::ProviderUnreachable {
        status: None,
        message: format!("invalid GitHub timestamp for {field}: {err}"),
    })
}

pub(crate) fn parse_optional_rfc3339(raw: Option<&str>) -> Option<OffsetDateTime> {
    raw.and_then(|value| OffsetDateTime::parse(value.trim(), &Rfc3339).ok())
}
