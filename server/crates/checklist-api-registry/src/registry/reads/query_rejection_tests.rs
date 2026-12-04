use super::*;

#[test]
fn events_query_rejection_is_content_free() {
    crate::registry::reads::query::rejects_unknown::<Resume>();
}

#[test]
fn history_query_rejection_is_content_free() {
    crate::registry::reads::query::rejects_unknown::<checklist_api::activity::HistoryInput>();
}

#[test]
fn triages_query_rejection_is_content_free() {
    crate::registry::reads::query::rejects_unknown::<TriageQuery>();
}
