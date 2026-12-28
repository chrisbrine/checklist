use super::*;

#[derive(Deserialize, Serialize)]
pub struct History {
    pub id: String,
    pub project_id: String,
    #[serde(default)]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub triage_id: Option<String>,
    pub kind: HistoryKind,
    pub event: String,
    pub actor: String,
    pub origin: String,
    pub occurred_at: String,
    pub text_preview: String,
    pub truncated: bool,
    pub delivery_state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rich: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision_state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    is_own: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub related: Option<Vec<TicketRef>>,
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
    pub status: RequestStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requester: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub withheld: Option<Vec<String>>,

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
pub enum RequestStatus {
    Open,
    Snoozed,
    Answered,
    Canceled,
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

// Keep the common wire order while letting the work view reject unknown fields.
// Flattening a shared record would change how Serde handles unknown keys.
macro_rules! received_records {
    (common { $($field:ident: $ty:ty),* $(,)? }
     work { $($task:ident),* }
     metadata { $($meta:ident),* }) => {
        #[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
        pub struct MessageMeta {
            $(#[serde(default, skip_serializing_if = "Option::is_none")]
            pub $meta: Option<String>,)*
        }

        #[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
        pub struct Received {
            $(pub $field: $ty,)*
            #[serde(flatten)]
            pub meta: MessageMeta,
        }

        #[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
        #[serde(deny_unknown_fields)]
        pub struct ReceivedWork {
            $(pub $field: $ty,)*
            $(#[serde(default, skip_serializing_if = "Option::is_none")]
            pub $task: Option<String>,)*
            $(#[serde(default, skip_serializing_if = "Option::is_none")]
            pub $meta: Option<String>,)*
        }
    };
}

received_records! {
    common {
        id: String, project_id: String, session_id: String, task_id: Option<String>,
        message_id: String, sender: String, origin: String, kind: String,
        created_at: String, text_preview: String, truncated: bool,
        delivery_state: String, acknowledged_at: Option<String>,
    }
    work { task_key, task_title, status_category }
    metadata { purpose, action_requested, expected_response_state }
}
