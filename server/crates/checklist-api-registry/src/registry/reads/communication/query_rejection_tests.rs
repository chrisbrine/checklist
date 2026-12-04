use super::*;

#[test]
fn deliveries_query_rejection_is_content_free() {
    crate::registry::reads::query::rejects_unknown::<DeliveryQuery>();
}
