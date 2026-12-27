use checklist_wire_reads::protocol::dto::{Decision, DefaultView, Icon, TicketSummary};
use serde::{Deserialize, Serialize};

#[derive(Deserialize, Serialize)]
pub struct ProjectCountRow {
    pub id: String,
    pub project_id: String,
    pub ticket_count: String,
}

#[derive(Deserialize, Serialize)]
pub struct ActiveAttemptRow {
    pub phase: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handler: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_checkpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_for_resource: Option<String>,
}

#[derive(Deserialize, Serialize)]
pub struct OverviewTicketRow {
    pub project_id: String,
    pub id: String,
    pub key: String,
    pub title: String,
    pub revision: String,
    pub status_id: String,
    pub category: String,
    pub status_name: String,
    pub readiness: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt: Option<ActiveAttemptRow>,
}

#[derive(Deserialize, Serialize)]
pub struct RecentReviewRow {
    pub project_id: String,
    pub id: String,
    pub task_id: String,
    pub key: String,
    pub title: String,
    pub verdict: String,
    pub created_at: String,
}

#[derive(Deserialize, Serialize)]
pub struct GroupPage<T> {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_version: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub available: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_version: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surface: Option<String>,
    #[serde(default = "Vec::new")]
    pub rows: Vec<T>,
    #[serde(default)]
    pub total: Option<String>,
    #[serde(default)]
    pub has_more: bool,
    #[serde(default)]
    pub next_cursor: Option<String>,
    #[serde(default)]
    pub previous_cursor: Option<String>,
}

#[derive(Deserialize, Serialize)]
pub struct OverviewGroups {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_counts: Option<GroupPage<ProjectCountRow>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needs_pickup: Option<GroupPage<OverviewTicketRow>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needs_review: Option<GroupPage<OverviewTicketRow>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needs_active: Option<GroupPage<OverviewTicketRow>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needs_quiet: Option<GroupPage<OverviewTicketRow>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needs_recovery: Option<GroupPage<OverviewTicketRow>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recent_reviews: Option<GroupPage<RecentReviewRow>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_since: Option<GroupPage<OverviewTicketRow>>,
}

#[derive(Deserialize, Serialize)]
pub struct OverviewEnvelope {
    pub schema_version: u8,
    pub workspace_version: u8,
    pub surface: String,
    pub groups: OverviewGroups,
}

#[derive(Deserialize, Serialize)]
pub struct OverviewRequestRow {
    pub project_id: String,
    pub id: String,
    pub kind: String,
    pub title: String,
    pub state: String,
    pub project_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_key: Option<String>,
}

#[derive(Deserialize, Serialize)]
pub struct OverviewSummaryPage {
    pub tickets_available: bool,
    pub requests_available: bool,
    #[serde(default)]
    pub matched_count: String,
    #[serde(default)]
    pub tasks: Vec<TicketSummary>,
    #[serde(default)]
    pub overview_request_count: String,
    #[serde(default)]
    pub overview_requests: Vec<OverviewRequestRow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overview_snoozed_count: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overview_actionable_count: Option<String>,
    #[serde(default)]
    pub previous_cursor: Option<String>,
    #[serde(default)]
    pub next_cursor: Option<String>,
    #[serde(default)]
    pub has_more: bool,
}

#[derive(Deserialize, Serialize)]
pub struct OverviewSummaryEnvelope {
    pub schema_version: u8,
    pub tickets_page: OverviewSummaryPage,
}

#[derive(Deserialize, Serialize)]
pub struct ProjectInfo {
    pub id: String,
    pub selector: String,
    pub name: String,
    pub revision: String,
    pub archived: bool,
    pub brief: String,
    pub pinned_decisions: Vec<Decision>,
    pub icon: Option<Icon>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_view: Option<DefaultView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_prefix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_gates: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overrides: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleanup: Option<Vec<String>>,
}
