use checklist_wire_reads::protocol::dto::{Decision, DefaultView, Icon, TicketSummary};
use serde::{Deserialize, Serialize};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectCountRow {
    pub id: String,
    pub project_id: String,
    pub ticket_count: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ActiveAttemptRow {
    pub phase: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handler: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_checkpoint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waiting_for_resource: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attempt: Option<ActiveAttemptRow>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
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
#[serde(deny_unknown_fields)]
pub struct GroupPage<T> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schema_version: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub available: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_version: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub surface: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rows: Option<Vec<T>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub has_more: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_cursor: Option<String>,
}

impl<T> GroupPage<T> {
    /// Denied slice marker emitted inside combined Overview without leaking rows or totals.
    pub fn unavailable() -> Self {
        Self {
            schema_version: None,
            available: Some(false),
            workspace_version: None,
            surface: None,
            rows: None,
            total: None,
            has_more: None,
            next_cursor: None,
            previous_cursor: None,
        }
    }

    /// Preview page embedded inside `GET /v1/workspace/overview?surface=overview`.
    pub fn preview(rows: Vec<T>, total: u64, next_cursor: Option<String>) -> Self {
        Self {
            schema_version: None,
            available: None,
            workspace_version: None,
            surface: None,
            rows: Some(rows),
            total: Some(total.to_string()),
            has_more: Some(next_cursor.is_some()),
            next_cursor,
            previous_cursor: None,
        }
    }

    /// Top-level focused group page for `GET /v1/workspace/overview?surface=<group>`.
    pub fn focused(
        surface: &str,
        rows: Vec<T>,
        total: u64,
        next_cursor: Option<String>,
        previous_cursor: Option<String>,
    ) -> Self {
        Self {
            schema_version: Some(1),
            available: None,
            workspace_version: Some(1),
            surface: Some(surface.to_owned()),
            rows: Some(rows),
            total: Some(total.to_string()),
            has_more: Some(next_cursor.is_some()),
            next_cursor,
            previous_cursor,
        }
    }
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OverviewGroups {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_counts: Option<GroupPage<ProjectCountRow>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub needs_pickup: Option<GroupPage<OverviewTicketRow>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub needs_review: Option<GroupPage<OverviewTicketRow>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub needs_active: Option<GroupPage<OverviewTicketRow>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub needs_quiet: Option<GroupPage<OverviewTicketRow>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub needs_recovery: Option<GroupPage<OverviewTicketRow>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recent_reviews: Option<GroupPage<RecentReviewRow>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completed_since: Option<GroupPage<OverviewTicketRow>>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OverviewEnvelope {
    pub schema_version: u8,
    pub workspace_version: u8,
    pub surface: String,
    pub groups: OverviewGroups,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OverviewRequestRow {
    pub project_id: String,
    pub id: String,
    pub kind: String,
    pub title: String,
    pub state: String,
    pub project_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_key: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overview_snoozed_count: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overview_actionable_count: Option<String>,
    #[serde(default)]
    pub previous_cursor: Option<String>,
    #[serde(default)]
    pub next_cursor: Option<String>,
    #[serde(default)]
    pub has_more: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct OverviewSummaryEnvelope {
    pub schema_version: u8,
    pub tickets_page: OverviewSummaryPage,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectInfo {
    pub id: String,
    pub selector: String,
    pub name: String,
    pub revision: String,
    pub archived: bool,
    pub brief: String,
    pub pinned_decisions: Vec<Decision>,
    pub icon: Option<Icon>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_view: Option<DefaultView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_prefix: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub required_gates: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overrides: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cleanup: Option<Vec<String>>,
}
