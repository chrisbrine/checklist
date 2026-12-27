use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct StatedRole {
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stated_at: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WorkItem {
    pub kind: String,
    pub project_id: String,
    pub id: String,
    pub key: String,
    pub title: String,
    pub state: String,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AgentWork {
    pub id: String,
    pub project_id: String,
    pub machine_id: Option<String>,
    pub label: String,
    pub provider: String,
    pub lifecycle: String,
    pub role: String,
    pub observation: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_contact: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stated_role: Option<StatedRole>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work: Option<Vec<WorkItem>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ComputerWork {
    pub project_id: String,
    pub id: String,
    pub label: String,
    pub session_count: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sessions: Option<Vec<AgentWork>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReceivedWork {
    pub id: String,
    pub project_id: String,
    pub session_id: String,
    pub task_id: Option<String>,
    pub message_id: String,
    pub sender: String,
    pub origin: String,
    pub kind: String,
    pub created_at: String,
    pub text_preview: String,
    pub truncated: bool,
    pub delivery_state: String,
    pub acknowledged_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_category: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_requested: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_response_state: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ActivityData {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ActivityRow {
    pub id: String,
    pub project_id: String,
    pub kind: String,
    pub created_at: String,
    pub data: ActivityData,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ActivityPage {
    pub schema_version: u8,
    pub workspace_version: u8,
    pub surface: String,
    #[serde(default)]
    pub project_id: Option<String>,
    pub rows: Vec<ActivityRow>,
    pub total: String,
    pub has_more: bool,
    #[serde(deserialize_with = "Option::deserialize")]
    pub next_cursor: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub previous_cursor: Option<String>,
}

// This shared page is closed, including its envelope and every nested row.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Page<T> {
    pub(super) schema_version: u8,
    pub(super) project_id: Option<String>,
    pub(super) parent_id: Option<String>,
    pub(super) rows: Vec<T>,
    pub(super) has_more: bool,
    #[serde(deserialize_with = "Option::deserialize")]
    pub(super) next_cursor: Option<String>,
}
