//! Package 3E's PostgreSQL and signed admission gate.

#[path = "identity/fixtures.rs"]
pub mod identity_fixture;
#[path = "communication/scenarios.rs"]
mod scenarios;

#[tokio::test]
async fn signed_image_answers_keep_explicit_marks_and_accept_native_proof_alone() {
    scenarios::signed_image_answers().await;
}

#[tokio::test]
async fn signed_text_answer_cannot_record_image_marks() {
    scenarios::signed_text_answer_cannot_record_image_marks().await;
}

fn compare(name: &str, actual: serde_json::Value) {
    let reference: serde_json::Value =
        serde_json::from_str(include_str!("../fixtures/3E/scenarios.json")).unwrap();
    assert_eq!(actual, reference[name], "{name}");
    println!("3E {name} {actual}");
}

#[tokio::test]
async fn ticket_routing_and_stale_generation() {
    compare("routing", scenarios::routing().await);
}

#[tokio::test]
async fn durable_transport_is_distinct_from_ack_and_reply() {
    compare("receipts", scenarios::receipts().await);
}

#[tokio::test]
async fn partial_verified_owner_answer_and_supersession() {
    compare("request", scenarios::requests().await);
}

#[tokio::test]
async fn human_request_answer_reaches_the_requester_once() {
    scenarios::requester_answer().await;
}

#[tokio::test]
async fn queued_notes_follow_the_same_conversation_to_its_new_generation() {
    scenarios::generation_carry().await;
}

#[tokio::test]
async fn authenticated_reads_continue_carry_in_batches() {
    scenarios::generation_carry_bound().await;
}

#[tokio::test]
async fn carry_lock_timeout_keeps_the_current_inbox() {
    scenarios::carry_lock_timeout_keeps_the_current_inbox().await;
}

#[tokio::test]
async fn re_enrollment_does_not_revive_a_receipt_fenced_by_a_capability_edit() {
    scenarios::carry_preserves_grant_fence().await;
}

#[tokio::test]
async fn received_page_requires_actual_copies_and_follows_ticket_status() {
    scenarios::received().await;
}

#[tokio::test]
async fn inbox_storage_order_and_generation() {
    compare("inbox", scenarios::inbox().await);
}

#[tokio::test]
async fn designation_requires_a_current_complete_signed_answer_and_respects_revocation() {
    compare("designation", scenarios::designation().await);
}

#[tokio::test]
async fn rich_ticket_notes_keep_one_scoped_group() {
    compare("note_inputs", scenarios::note_inputs().await);
}

#[tokio::test]
async fn chart_numbers_match_swift_in_storage() {
    compare("chart_numbers", scenarios::chart_numbers().await);
}

#[tokio::test]
async fn receipt_projects_only_safe_transport_metadata() {
    compare("receipt_privacy", scenarios::receipt_privacy().await);
}

#[tokio::test]
async fn reply_cannot_cross_designation_replacement() {
    scenarios::reply_designation().await;
}

#[tokio::test]
async fn earlier_answer_coverage_spans_internal_pages_and_form_revisions() {
    scenarios::paged_earlier_answers().await;
}

#[tokio::test]
async fn rich_note_at_the_wire_boundary_can_be_saved_and_read() {
    scenarios::large_rich_note().await;
}

#[tokio::test]
async fn reply_pins_both_ordinary_project_grant_generations() {
    scenarios::reply_project_grant().await;
}
