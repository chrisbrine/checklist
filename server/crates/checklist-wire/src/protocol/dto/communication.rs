use super::*;

#[derive(Default, Deserialize, Serialize)]
struct MessageMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    purpose: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    action_requested: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expected_response_state: Option<String>,
}

#[derive(Deserialize, Serialize)]
pub struct History {
    pub id: String,
    pub project_id: String,
    pub task_id: String,
    pub kind: HistoryKind,
    pub event: String,
    pub actor: String,
    pub origin: String,
    pub occurred_at: String,
    pub text_preview: String,
    pub truncated: bool,
    pub delivery_state: Option<String>,
    #[serde(flatten)]
    meta: MessageMeta,
}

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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review: Option<MediaReview>,
    pub title: String,
    status: RequestStatus,
    blocking: bool,
    pub created_at: String,
}

// `candidate` is the place among several candidates, from 1. `take` says whether the file stands in the
// slot of the take itself, when the layout names that slot. A file without a `reference` is shown as a take.
record!(MediaOriginal {
    reference_id: String, version: String, sha256: String, filename: String, size: String,
    candidate: Option<u32>, reference: Option<MediaReference>, take: Option<bool>,
});
// A reference of the layout: its place in the layout's order and the label of its slot.
record!(MediaReference {
    place: u32,
    label: String
});
// What the Media review page draws besides the files. An older server sends none (CL-825), or no title and number (CL-877).
record!(MediaReview {
    round_title: Option<String>, candidates: Option<u32>, frame_rate: Option<f64>, suggestion: Option<MediaSuggestion>,
});
// The agent's free text and its choice. It is advice and never a decision.
#[derive(Deserialize, Serialize)]
pub struct MediaSuggestion {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub disposition: String,
    pub note: String,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
}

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

// Only the media list has `review_count`, the rounds that wait, and `review_type_count`, the types that are turned on.
record!(NeedsYou {
    schema_version: u8, project_id: Option<String>, rows: Vec<RequestSummary>,
    open_count: String, snoozed_count: String, answered_count: String,
    review_count: Option<String>, review_type_count: Option<String>,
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
#[derive(Deserialize, Serialize)]
pub struct Received {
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
    acknowledged_at: Option<String>,
    #[serde(flatten)]
    meta: MessageMeta,
}
