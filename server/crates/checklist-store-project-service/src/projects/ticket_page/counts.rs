use super::Input;
use checklist_store_workspace_queries::ticket_page::counts as shared;

pub(super) fn uses_counter_scoped(input: &Input) -> bool {
    input.epic_id.is_none() && input.triage_id.is_none() && input.keys.is_none()
}

pub(super) fn uses_fast_worker(input: &Input) -> bool {
    !input.owner_view()
        && uses_counter_scoped(input)
        && input.query().is_empty()
        && input.status_ids.is_empty()
}

pub(super) fn uses_fast_board(input: &Input) -> bool {
    let Some(view) = input.view.as_ref() else {
        return false;
    };
    uses_counter_scoped(input)
        && input.query().is_empty()
        && matches!(view.surface.as_str(), "tickets" | "archived")
        && shared::is_default_board_view(view)
}
