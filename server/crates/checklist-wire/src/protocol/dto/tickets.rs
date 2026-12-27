mod external;

use super::*;

pub use external::*;

opt_record!(TicketSummary {
    id: String, project_id: String, key: String, title: String, revision: String,
    status_id: String, status_name: String, status_category: String, kind: Option<String>,
    readiness: String, priority: Option<String>, epic_id: Option<String>, triage_id: Option<String>,
    planned_assignee: Option<String>, actual_assignee: Option<String>,
    waiting_for_resource: Option<String>, active_progress: Option<String>,
    active_progress_truncated: Option<bool>, tags: Vec<Tag>, archived: bool,
    updated_at: Option<String>, order: Option<String>;
    source: TicketSource, trashed: bool, status_reason: String, waits_for: TicketRef,
    waits_count: String, waits_ids: Vec<String>, request_count: String, file_count: String,
    entered_at: String, created_at: String, planned_kind: String, quiet_after: String;
    waits_more: bool
});
record!(Tag { id: String, name: String, color: Option<String> });
opt_record!(TicketDetail {
    summary: TicketSummary, brief: String, acceptance: Vec<Acceptance>, evidence: Option<Evidence>;
    external_refs: Vec<ExternalItemRefDto>, providers: Vec<DetailProviderDto>, step: Step,
    status_reason: Reason, acceptance_revision: String, earlier_keys: Vec<String>,
    pending_rules: String, requirements: ReviewRequirements
});
record!(Acceptance; id: String, text: String);
record!(Evidence; manifest_id: String, sha256: String, acceptance_revision: String);
record!(Facet; id: String, project_id: String, name: String);
opt_record!(TicketFacets {
    statuses: Vec<Taxon>, tags: Vec<Taxon>, epics: Vec<Facet>, triages: Vec<Facet>;
    sources: Vec<SourceFacet>
});
record!(TicketCounts; scoped: String, matched: String, categories: Vec<CategoryCount>);
record!(CategoryCount; category: String, count: String);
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

opt_record!(Attempt {
    id: String, project_id: String, task_id: String, revision: String, phase: String,
    state: String, holder: Option<String>, checkpoint: Option<String>, outcome: Option<String>,
    parent_attempt_id: Option<String>, started_at: Option<String>, ended_at: Option<String>;
    provider: String, is_owner: bool, is_current: bool, waiting: String, quiet_since: String;
    last_checkpoint_at: String
});
opt_record!(ReviewGate {
    id: String, project_id: String, task_id: String, revision: String, gate: String,
    manifest_id: String, sha256: String, state: String, verdict: Option<String>,
    verdict_id: Option<String>;
    reviewer: String, rationale: String, report: String, decided_at: String,
    submission_id: String, is_current: bool
});
record!(ReviewGateContext;
    id: String, project_id: String, task_id: String, gate: String, manifest_id: String, sha256: String,
);
opt_record!(ReviewFinding {
    id: String, project_id: String, task_id: String, revision: String, gate: String,
    request_id: String, parent_gate: ReviewGateContext, manifest_id: String, sha256: String,
    severity: String, disposition: String, text: String;
    resolution: String;
    waived_reason: String
});

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReviewRow {
    Gate(ReviewGate),
    Finding(ReviewFinding),
}

opt_record!(Relation {
    id: String, project_id: String, task_id: String, revision: String, relation: String,
    source_id: String, target_id: String, target_key: String, required: Option<bool>, state: String;
    other: TicketRef, satisfied: bool, reason: String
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleaned_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    is_reference: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added_at: Option<String>,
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
