//! The shared pages of the Mac app as `checklist_difftest::pages` compares them with the answers of the server (CL-993).

use checklist_difftest::pages::{Pages, Read};
use checklist_web_core as page;
use serde_json::Value;
use std::sync::LazyLock;

macro_rules! reads {
    ($($path:literal => $decode:ident,)*) => { &[$(($path, stringify!($decode), page::$decode),)*] };
}

/// `apps/web` names the same decoder for each read. A new read has to come here, else its suite fails. `~`: one project.
const DECODERS: &[Read] = reads! {
    "agents" => decode_agents,
    "agents/roster" => decode_agents_roster,
    "agents/{id}/received" => decode_agent_received,
    "tickets" => decode_all_tickets,
    "workspace" => decode_needs_you,
    "workspace/activity" => decode_workspace_activity,
    "workspace/overview" => decode_workspace_overview,
    "workspace/overview/{group}" => decode_workspace_overview_group,
    "workspace/overview/summary" => decode_workspace_summary,
    "~" => decode_project_detail,
    "~/batches/{id}" => decode_batch_detail,
    "~/epics" => decode_epics,
    "~/history" => decode_ticket_history,
    "~/media/rounds" => decode_media_rounds,
    "~/media/rounds/{id}" => decode_media_round,
    "~/media/rounds/{id}/counts" => decode_media_counts,
    "~/media/rounds/{id}/items" => decode_media_items,
    "~/media/rounds/{id}/items/{id}" => decode_media_item,
    "~/media/rounds/{id}/items/{id}/examples" => decode_media_examples,
    "~/media/types" => decode_media_types,
    "~/messages/{id}" => decode_note_detail,
    "~/messages/{id}/deliveries" => decode_note_deliveries,
    "~/policy" => decode_policy,
    "~/requests/{id}" => decode_request_detail,
    "~/requests/{id}/answers" => decode_request_answers,
    "~/requests/{id}/files" => decode_request_files,
    "~/requests/{id}/recipients" => decode_request_recipients,
    "~/taxonomy" => decode_taxonomy,
    "~/tickets" => decode_rich_tickets,
    "~/tickets/{id}" => decode_ticket_detail,
    "~/tickets/{id}/attachments" => decode_ticket_attachments,
    "~/tickets/{id}/attempts" => decode_ticket_attempts,
    "~/tickets/{id}/earlier-files" => decode_earlier_files,
    "~/tickets/{id}/health" => decode_ticket_health,
    "~/tickets/{id}/relations" => decode_ticket_relations,
    "~/tickets/{id}/requests" => decode_ticket_requests,
    "~/tickets/{id}/review" => decode_ticket_review,
    "~/tickets/{id}/sources" => decode_ticket_sources,
    "~/tickets/{id}/submissions" => decode_submissions,
    "~/tickets/{id}/submissions/{id}" => decode_submission_detail,
    "~/triages" => decode_triages,
    "~/triages/{id}/batches" => decode_triage_batches,
    "~/triages/{id}/stays" => decode_triage_stays,
};

static PAGES: LazyLock<Pages> = LazyLock::new(|| {
    let names = include_str!("../../../../../apps/macos/Tests/Shared/page-names.json");
    let answers = include_str!("../../../../../apps/macos/Tests/Shared/page-answers.json");
    Pages::new(names, answers, DECODERS)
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
