use super::*;

record!(History {
    id: String, project_id: String, task_id: String, kind: HistoryKind, event: String,
    actor: String, origin: String, occurred_at: String, text_preview: String, truncated: bool,
    delivery_state: Option<String>,
});

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryKind {
    Event,
    Message,
}

#[derive(Deserialize, Serialize)]
pub struct RequestSummary {
    pub id: String,
    pub project_id: String,
    pub task_id: Option<String>,
    pub revision: String,
    pub form_revision: String,
    pub kind: RequestKind,
    pub target_id: Option<String>,
    pub round_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub originals: Option<Vec<MediaOriginal>>,
    pub title: String,
    status: RequestStatus,
    blocking: bool,
    pub created_at: String,
}

record!(MediaOriginal {
    reference_id: String,
    version: String,
    sha256: String,
    filename: String,
    size: String,
});

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum RequestStatus {
    Open,
    Snoozed,
    Answered,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestKind {
    Request,
    Media,
}

record!(NeedsYou {
    schema_version: u8, project_id: Option<String>, rows: Vec<RequestSummary>,
    open_count: String, snoozed_count: String, answered_count: String,
    has_more: bool, next_cursor: Option<String>,
});
record!(RequestDetail {
    summary: RequestSummary, description: String, fields: Vec<RequestField>, answers: Vec<Answer>,
    target: Option<RequestTarget>,
});
record!(RequestField {
    id: String, label: String, kind: String, required: bool, multiple: bool, allow_custom: bool, options: Vec<Choice>,
});
record!(Choice {
    id: String,
    label: String
});
record!(Answer { id: String, origin: String, form_revision: String, created_at: String, values: Vec<AnswerValue> });
record!(AnswerValue { field_id: String, text: Option<String>, choice_ids: Vec<String>, files: Vec<RequestedFile> });
record!(RequestedFile { id: String, display_name: String, size: Option<String>, sha256: Option<String> });
record!(RequestTarget { manifest_id: Option<String>, attachment_id: Option<String>, sha256: String });

record!(Computer {
    project_id: String,
    id: String,
    label: String,
    session_count: String
});
record!(Agent {
    id: String, project_id: String, machine_id: Option<String>, label: String, provider: String,
    lifecycle: String, role: String, observation: String,
});
record!(Received {
    id: String, project_id: String, session_id: String, task_id: Option<String>,
    message_id: String, sender: String, origin: String, kind: String, created_at: String,
    text_preview: String, truncated: bool, delivery_state: String, acknowledged_at: Option<String>,
});
