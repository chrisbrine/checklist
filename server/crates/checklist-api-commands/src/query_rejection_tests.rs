use super::routes::{ReceiptScope, Wait};

#[test]
fn command_status_query_rejection_is_content_free() {
    checklist_api_registry_core::rejects_unknown::<ReceiptScope>();
}

#[test]
fn operation_query_rejection_is_content_free() {
    checklist_api_registry_core::rejects_unknown::<ReceiptScope>();
}

#[test]
fn operation_wait_query_rejection_is_content_free() {
    checklist_api_registry_core::rejects_unknown::<Wait>();
}
