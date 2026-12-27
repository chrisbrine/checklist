use super::*;

#[derive(Deserialize, Serialize)]
pub struct RequestDetail {
    pub summary: RequestSummary,
    pub description: String,
    pub fields: Vec<RequestField>,
    pub answers: Vec<Answer>,
    pub target: Option<RequestTarget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub form_identity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protected: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actions: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub withheld: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<RequestCommand>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<Vec<RequestFile>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_totals: Option<FileTotals>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forms: Option<Vec<AnswerForm>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer_total: Option<String>,
}
#[derive(Deserialize, Serialize)]
pub struct RequestField {
    pub id: String,
    pub label: String,
    pub kind: String,
    pub required: bool,
    pub multiple: bool,
    pub allow_custom: bool,
    pub options: Vec<Choice>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<RequestCommand>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explains_file: Option<bool>,
}
record!(Choice {
    id: String,
    label: String
});
#[derive(Deserialize, Serialize)]
pub struct Answer {
    pub id: String,
    pub origin: String,
    pub form_revision: String,
    pub created_at: String,
    pub values: Vec<AnswerValue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub complete: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explanation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub form: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipients: Option<Vec<AnswerRecipient>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipient_total: Option<String>,
}
#[derive(Deserialize, Serialize)]
pub struct AnswerValue {
    pub field_id: String,
    pub text: Option<String>,
    pub choice_ids: Vec<String>,
    pub files: Vec<RequestedFile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_text: Option<String>,
}
record!(RequestedFile { id: String, display_name: String, size: Option<String>, sha256: Option<String> });
record!(RequestTarget { manifest_id: Option<String>, attachment_id: Option<String>, sha256: String });

record!(RequestCommand { text: String, expected: Option<String>, reason: Option<String>, has_folder: bool });
record!(RequestFile { attachment_id: String, task_id: String, name: String, version: Option<String>, sha256: Option<String>,
    size: Option<String>, media_type: Option<String>, kept: bool, form_revision: Option<String>, recorded_at: Option<String> });
record!(FileTotals {
    submitted: String,
    earlier_request: String,
    earlier_review: String
});
record!(AnswerForm { revision: String, fields: Vec<RequestField> });
record!(AnswerRecipient { place: String, name: Option<String>, state: String });

impl AnswerRecipient {
    pub fn known_state(state: &str) -> bool {
        matches!(
            state,
            "queued"
                | "acknowledged"
                | "addressed"
                | "delivered"
                | "failed"
                | "unknown"
                | "saved_for_pickup"
                | "fenced"
                | "quarantined"
        )
    }
}

#[derive(Deserialize, Serialize)]
pub struct AnswerPage {
    #[serde(flatten)]
    pub page: Page<Answer>,
    pub forms: Vec<AnswerForm>,
    pub withheld: Vec<String>,
}
#[derive(Deserialize, Serialize)]
pub struct FilePage {
    #[serde(flatten)]
    pub page: Page<RequestFile>,
    pub kind: String,
}
#[derive(Deserialize, Serialize)]
pub struct RecipientPage {
    #[serde(flatten)]
    pub page: Page<AnswerRecipient>,
    pub request_id: String,
    pub answer_id: String,
    pub withheld: Vec<String>,
}
