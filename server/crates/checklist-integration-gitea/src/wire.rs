//! Wire JSON representations for Gitea REST `/api/v1` endpoints.

use checklist_integration_core::{ExternalActor, SourceError};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct GiteaUser {
    pub(crate) login: String,
    #[serde(default)]
    pub(crate) full_name: Option<String>,
    #[serde(default)]
    pub(crate) user_type: Option<i64>,
}

impl GiteaUser {
    pub(crate) fn into_actor(self) -> ExternalActor {
        let lower = self.login.to_ascii_lowercase();
        let is_bot =
            self.user_type == Some(3) || lower.ends_with("[bot]") || lower.ends_with("-bot");
        let display_name = self
            .full_name
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty());
        ExternalActor {
            handle: self.login,
            display_name,
            is_bot,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct GiteaRepo {
    pub(crate) id: u64,
    pub(crate) full_name: String,
    #[serde(default)]
    pub(crate) private: bool,
    #[serde(default)]
    pub(crate) internal: bool,
    #[serde(default)]
    pub(crate) html_url: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct GiteaRepoSearchResponse {
    #[serde(default)]
    pub(crate) data: Option<Vec<GiteaRepo>>,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct GiteaLabel {
    pub(crate) name: String,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct GiteaMilestone {
    pub(crate) title: String,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct GiteaIssueRepository {
    #[serde(default)]
    pub(crate) full_name: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct GiteaAsset {
    pub(crate) id: u64,
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) size: Option<u64>,
    pub(crate) browser_download_url: String,
    #[serde(default)]
    pub(crate) mime_type: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct GiteaIssue {
    pub(crate) number: u64,
    pub(crate) title: String,
    #[serde(default)]
    pub(crate) body: Option<String>,
    pub(crate) state: String,
    pub(crate) html_url: String,
    #[serde(default)]
    pub(crate) user: Option<GiteaUser>,
    #[serde(default)]
    pub(crate) labels: Option<Vec<GiteaLabel>>,
    #[serde(default)]
    pub(crate) assignees: Option<Vec<GiteaUser>>,
    #[serde(default)]
    pub(crate) assignee: Option<GiteaUser>,
    #[serde(default)]
    pub(crate) milestone: Option<GiteaMilestone>,
    #[serde(default)]
    pub(crate) comments: Option<u64>,
    pub(crate) created_at: String,
    pub(crate) updated_at: String,
    #[serde(default)]
    pub(crate) pull_request: Option<Value>,
    #[serde(default)]
    pub(crate) repository: Option<GiteaIssueRepository>,
    #[serde(default)]
    pub(crate) assets: Option<Vec<GiteaAsset>>,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct GiteaComment {
    pub(crate) id: u64,
    #[serde(default)]
    pub(crate) body: Option<String>,
    #[serde(default)]
    pub(crate) user: Option<GiteaUser>,
    pub(crate) created_at: String,
    #[serde(default)]
    pub(crate) updated_at: Option<String>,
    #[serde(default)]
    pub(crate) assets: Option<Vec<GiteaAsset>>,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct GiteaRefIssue {
    #[serde(default)]
    pub(crate) number: Option<u64>,
    #[serde(default)]
    pub(crate) html_url: Option<String>,
    #[serde(default)]
    pub(crate) pull_request: Option<Value>,
    #[serde(default)]
    pub(crate) repository: Option<GiteaIssueRepository>,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct GiteaTimelineEvent {
    #[serde(rename = "type", default)]
    pub(crate) event_type: Option<String>,
    #[serde(default)]
    pub(crate) user: Option<GiteaUser>,
    #[serde(default)]
    pub(crate) created_at: Option<String>,
    #[serde(default)]
    pub(crate) ref_issue: Option<GiteaRefIssue>,
    #[serde(default)]
    pub(crate) ref_commit_sha: Option<String>,
    #[serde(default)]
    pub(crate) html_url: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct GiteaErrorBody {
    #[serde(default)]
    pub(crate) message: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct GiteaCreateCommentPayload<'a> {
    pub(crate) body: &'a str,
}

#[derive(Serialize)]
pub(crate) struct GiteaPatchStatePayload<'a> {
    pub(crate) state: &'a str,
}

pub(crate) fn parse_timestamp(
    raw: &str,
    field: &'static str,
) -> Result<OffsetDateTime, SourceError> {
    OffsetDateTime::parse(raw.trim(), &Rfc3339).map_err(|err| SourceError::ProviderUnreachable {
        status: None,
        message: format!("invalid Gitea RFC3339 {field}: {err}"),
    })
}

pub(crate) fn parse_optional_timestamp(raw: Option<&str>) -> Option<OffsetDateTime> {
    let text = raw?.trim();
    if text.is_empty() {
        return None;
    }
    OffsetDateTime::parse(text, &Rfc3339).ok()
}
