use super::*;

opt_record!(Project {
    id: String, selector: String, name: String, revision: String, archived: bool,
    brief: String, pinned_decisions: Vec<Decision>, icon: Option<Icon>;
    default_view: DefaultView
});
record!(Decision {
    id: String,
    text: String
});
#[derive(Deserialize, Serialize)]
pub struct Icon {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub object_id: Option<String>,
    pub version: String,
    pub sha256: String,
}
record!(Policy {
    project_id: String, revision: String, text: String, rules: Vec<String>,
    routing_preset: String, allowed_providers: Vec<String>, roles: Vec<PolicyRole>,
    review_batch_policy: String,
});
record!(PolicyRole { role: String, providers: Vec<String>, preferred_provider: Option<String> });
record!(Taxon {
    id: String, project_id: String, name: String, color: Option<String>,
    category: Option<String>, revision: String, sort_order: String, retired: bool,
});
record!(Taxonomy { project_id: String, revision: String, statuses: Vec<Taxon>, tags: Vec<Taxon> });
opt_record!(Epic {
    id: String, project_id: String, key: String, title: String, summary: String,
    revision: String, status: String, archived: bool, ticket_count: String;
    completed_count: String, brief: String
});
opt_record!(Triage {
    id: String, project_id: String, key: String, name: String, purpose: String,
    revision: String, archived: bool, status_state: TriageStatus, status_name: Option<String>,
    member_count: String, orchestrator: Option<Orchestrator>;
    status_counts: Vec<StatusCount>, matched_counts: Vec<StatusCount>,
    orchestration: TriageOrchestration, created_at: String
});
record!(Orchestrator {
    label: String,
    provider: String,
    current: bool
});

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TriageStatus {
    Uniform,
    Mixed,
    Empty,
}
