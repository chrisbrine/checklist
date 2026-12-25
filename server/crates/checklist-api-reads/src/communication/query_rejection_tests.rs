use super::*;

#[test]
fn deliveries_query_rejection_is_content_free() {
    checklist_api_registry_core::rejects_unknown::<DeliveryQuery>();
}
