use super::routes::{Resume, TriageQuery};

#[test]
fn events_query_rejection_is_content_free() {
    checklist_api_registry_core::rejects_unknown::<Resume>();
}

#[test]
fn history_query_rejection_is_content_free() {
    checklist_api_registry_core::rejects_unknown::<checklist_api::activity::HistoryInput>();
}

#[test]
fn triages_query_rejection_is_content_free() {
    checklist_api_registry_core::rejects_unknown::<TriageQuery>();
}
