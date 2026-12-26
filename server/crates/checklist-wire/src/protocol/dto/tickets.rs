mod external;

use super::*;

pub use external::*;

#[derive(Deserialize, Serialize)]
pub struct TicketSummary {
    pub id: String,
    pub project_id: String,
    pub key: String,
    pub title: String,
    pub revision: String,
    pub status_id: String,
    pub status_name: String,
    pub status_category: String,
    pub kind: Option<String>,
    pub readiness: String,
    pub priority: Option<String>,
    pub epic_id: Option<String>,
    pub triage_id: Option<String>,
    pub planned_assignee: Option<String>,
    pub actual_assignee: Option<String>,
    pub waiting_for_resource: Option<String>,
    pub active_progress: Option<String>,
    pub active_progress_truncated: Option<bool>,
    pub tags: Vec<Tag>,
    pub archived: bool,
    pub updated_at: Option<String>,
    pub order: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<TicketSource>,
}
record!(Tag { id: String, name: String, color: Option<String> });
#[derive(Deserialize, Serialize)]
pub struct TicketDetail {
    pub summary: TicketSummary,
    pub brief: String,
    pub acceptance: Vec<Acceptance>,
    pub evidence: Option<Evidence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_refs: Option<Vec<ExternalItemRefDto>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub providers: Option<Vec<DetailProviderDto>>,
}
record!(Acceptance {
    id: String,
    text: String
});
record!(Evidence {
    manifest_id: String,
    sha256: String,
    acceptance_revision: String
});
record!(Facet {
    id: String,
    project_id: String,
    name: String
});
#[derive(Deserialize, Serialize)]
pub struct TicketFacets {
    pub statuses: Vec<Taxon>,
    pub tags: Vec<Taxon>,
    pub epics: Vec<Facet>,
    pub triages: Vec<Facet>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sources: Option<Vec<SourceFacet>>,
}
record!(TicketCounts {
    scoped: String,
    matched: String,
    categories: Vec<CategoryCount>
});
record!(CategoryCount {
    category: String,
    count: String
});
#[derive(Deserialize, Serialize)]
pub struct TicketPage {
    pub schema_version: u8,
    pub tickets_page: TicketWindow,
}
#[derive(Deserialize, Serialize)]
pub struct TicketWindow {
    pub project_id: Option<String>,
    pub units: Vec<TicketUnit>,
    pub counts: TicketCounts,
    pub facets: TicketFacets,
    pub has_more: bool,
    #[serde(deserialize_with = "nullable")]
    pub next_cursor: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TicketUnit {
    Ticket { ticket: Box<TicketSummary> },
    Triage { triage: Box<Triage> },
}

record!(Attempt {
    id: String, project_id: String, task_id: String, revision: String, phase: String,
    state: String, holder: Option<String>, checkpoint: Option<String>, outcome: Option<String>,
    parent_attempt_id: Option<String>, last_checkpoint_at: Option<String>,
    started_at: Option<String>, ended_at: Option<String>,
});
record!(ReviewGate {
    id: String, project_id: String, task_id: String, revision: String, gate: String,
    manifest_id: String, sha256: String, state: String, verdict: Option<String>, verdict_id: Option<String>,
});
record!(ReviewGateContext {
    id: String,
    project_id: String,
    task_id: String,
    gate: String,
    manifest_id: String,
    sha256: String,
});
record!(ReviewFinding {
    id: String,
    project_id: String,
    task_id: String,
    revision: String,
    gate: String,
    request_id: String,
    parent_gate: ReviewGateContext,
    manifest_id: String,
    sha256: String,
    severity: String,
    disposition: String,
    text: String,
});

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReviewRow {
    Gate(ReviewGate),
    Finding(ReviewFinding),
}

record!(Relation {
    id: String, project_id: String, task_id: String, revision: String, relation: String,
    source_id: String, target_id: String, target_key: String, required: Option<bool>, state: String,
});
#[derive(Deserialize, Serialize)]
pub struct Attachment {
    pub id: String,
    pub project_id: String,
    pub task_id: String,
    pub version: String,
    pub sha256: Option<String>,
    media_type: MediaType,
    pub display_name: String,
    preview_available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<Preview>,
    pub availability: String,
}

record!(Preview {
    version: String,
    sha256: String
});
#[derive(Deserialize, Serialize)]
enum MediaType {
    #[serde(rename = "application/octet-stream")]
    Binary,
    #[serde(rename = "application/pdf")]
    Pdf,
    #[serde(rename = "image/png")]
    Png,
    #[serde(rename = "image/jpeg")]
    Jpeg,
    #[serde(rename = "image/webp")]
    Webp,
    #[serde(rename = "image/gif")]
    Gif,
    #[serde(rename = "text/plain")]
    Text,
    #[serde(rename = "audio/mpeg")]
    Mp3,
    #[serde(rename = "video/mp4")]
    Mp4,
    #[serde(rename = "video/webm")]
    Webm,
    #[serde(rename = "audio/ogg")]
    Ogg,
    #[serde(rename = "audio/wav")]
    Wav,
}
