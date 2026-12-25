use super::*;

#[test]
fn schedule_query_rejection_is_content_free() {
    checklist_api_registry_core::rejects_unknown::<Schedule>();
}

#[test]
fn result_page_query_rejection_is_content_free() {
    checklist_api_registry_core::rejects_unknown::<ResultPage>();
}

#[test]
fn part_query_rejection_is_content_free() {
    checklist_api_registry_core::rejects_unknown::<Part>();
}
