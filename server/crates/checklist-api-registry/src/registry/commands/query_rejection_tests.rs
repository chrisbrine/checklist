use super::*;

#[test]
fn command_status_query_rejection_is_content_free() {
    crate::registry::reads::query::rejects_unknown::<ReceiptScope>();
}

#[test]
fn operation_query_rejection_is_content_free() {
    crate::registry::reads::query::rejects_unknown::<ReceiptScope>();
}

#[test]
fn operation_wait_query_rejection_is_content_free() {
    crate::registry::reads::query::rejects_unknown::<Wait>();
}
