//! Triage route metadata for the shared project HTTP registry.

pub const LIST_PATH: &str = "/v1/projects/{project_id}/triages";
pub const COMMANDS: &[&str] = &[
    "triage_create",
    "triage_edit",
    "triage_orchestrate",
    "triage_transition",
];
