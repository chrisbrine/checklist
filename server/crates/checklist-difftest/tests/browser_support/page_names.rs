//! The shared pages of the Mac app as `checklist_difftest::pages` compares them with the answers of the server (CL-993).

use checklist_difftest::pages::{Decoder, Pages};
use checklist_web_core as page;
use serde_json::Value;
use std::sync::LazyLock;

/// `apps/web` names the same decoder for each read. A new read has to come here, else its suite fails. `~`: one project.
const DECODERS: [(&str, Decoder); 43] = [
    ("agents", page::decode_agents),
    ("agents/roster", page::decode_agents_roster),
    ("agents/{id}/received", page::decode_agent_received),
    ("tickets", page::decode_all_tickets),
    ("workspace", page::decode_needs_you),
    ("workspace/activity", page::decode_workspace_activity),
    ("workspace/overview", page::decode_workspace_overview),
    (
        "workspace/overview/{group}",
        page::decode_workspace_overview_group,
    ),
    ("workspace/overview/summary", page::decode_workspace_summary),
    ("~", page::decode_project_detail),
    ("~/batches/{id}", page::decode_batch_detail),
    ("~/epics", page::decode_epics),
    ("~/history", page::decode_ticket_history),
    ("~/media/rounds", page::decode_media_rounds),
    ("~/media/rounds/{id}", page::decode_media_round),
    ("~/media/rounds/{id}/counts", page::decode_media_counts),
    ("~/media/rounds/{id}/items", page::decode_media_items),
    ("~/media/rounds/{id}/items/{id}", page::decode_media_item),
    (
        "~/media/rounds/{id}/items/{id}/examples",
        page::decode_media_examples,
    ),
    ("~/media/types", page::decode_media_types),
    ("~/messages/{id}", page::decode_note_detail),
    ("~/messages/{id}/deliveries", page::decode_note_deliveries),
    ("~/policy", page::decode_policy),
    ("~/requests/{id}", page::decode_request_detail),
    ("~/requests/{id}/answers", page::decode_request_answers),
    ("~/requests/{id}/files", page::decode_request_files),
    (
        "~/requests/{id}/recipients",
        page::decode_request_recipients,
    ),
    ("~/taxonomy", page::decode_taxonomy),
    ("~/tickets", page::decode_rich_tickets),
    ("~/tickets/{id}", page::decode_ticket_detail),
    (
        "~/tickets/{id}/attachments",
        page::decode_ticket_attachments,
    ),
    ("~/tickets/{id}/attempts", page::decode_ticket_attempts),
    ("~/tickets/{id}/earlier-files", page::decode_earlier_files),
    ("~/tickets/{id}/health", page::decode_ticket_health),
    ("~/tickets/{id}/relations", page::decode_ticket_relations),
    ("~/tickets/{id}/requests", page::decode_ticket_requests),
    ("~/tickets/{id}/review", page::decode_ticket_review),
    ("~/tickets/{id}/sources", page::decode_ticket_sources),
    ("~/tickets/{id}/submissions", page::decode_submissions),
    (
        "~/tickets/{id}/submissions/{id}",
        page::decode_submission_detail,
    ),
    ("~/triages", page::decode_triages),
    ("~/triages/{id}/batches", page::decode_triage_batches),
    ("~/triages/{id}/stays", page::decode_triage_stays),
];

static PAGES: LazyLock<Pages> = LazyLock::new(|| {
    let names = include_str!("../../../../../apps/macos/Tests/Shared/page-names.json");
    let answers = include_str!("../../../../../apps/macos/Tests/Shared/page-answers.json");
    Pages::new(names, answers, &DECODERS)
});

pub(crate) fn check(address: &str, body: &Value) {
    PAGES.check(address, body);
}

pub(crate) fn kept(suite: &str, address: &str, project: &str, body: &Value) {
    PAGES.kept(suite, address, project, body);
}

pub(crate) fn examples(suite: &str, project: &str) -> Vec<(String, bool)> {
    PAGES.examples(suite, project)
}
