use super::*;

#[test]
fn schedule_query_rejection_is_content_free() {
    crate::registry::reads::query::rejects_unknown::<Schedule>();
}

#[test]
fn result_page_query_rejection_is_content_free() {
    crate::registry::reads::query::rejects_unknown::<ResultPage>();
}

#[test]
fn part_query_rejection_is_content_free() {
    crate::registry::reads::query::rejects_unknown::<Part>();
}
