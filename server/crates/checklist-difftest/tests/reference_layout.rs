//! CL-712: compact reference index layouts proved against the production
//! `epic_incoming_refs` trigger on a disposable PostgreSQL 19 store. Each
//! layout is maintained by a shadow trigger in the same statements and must
//! match the oracle's edge sets, lookups and deletion decisions after every step.
//! CL-769 adds the production L3 layout and its importer, backfill and validation paths;
//! CL-782 runs every production reader on both layouts through the reader gate.
#[path = "reference_layout/consumers.rs"]
mod consumers;
#[path = "reference_layout/cutover.rs"]
mod cutover;
#[path = "reference_layout/fixture.rs"]
mod fixture;
#[path = "reference_layout/gates.rs"]
mod gates;
#[path = "reference_layout/identity.rs"]
mod identity;
#[path = "identity/fixtures.rs"]
pub mod identity_fixture;
#[path = "reference_layout/live.rs"]
mod live;
#[path = "reference_layout/oracle.rs"]
mod oracle;

#[tokio::test]
async fn compact_layouts_match_oracle_edge_cases() {
    fixture::edge_cases().await;
}

#[tokio::test]
async fn compact_layouts_match_oracle_random_documents() {
    fixture::random_documents().await;
}

#[tokio::test]
async fn production_l3_matches_oracle_through_importer_backfill_and_validation() {
    live::importer_backfill_and_validation().await;
}

#[tokio::test]
async fn event_identity_changes_refuse_and_layouts_stay_exact() {
    identity::event_identity_is_immutable().await;
}

#[tokio::test]
async fn readers_cut_over_to_l3_and_roll_back_with_identical_answers() {
    cutover::readers_cut_over_and_roll_back().await;
}

#[tokio::test]
async fn reader_switch_and_l0_retirement_refuse_without_recorded_parity() {
    gates::reader_and_retirement_gates().await;
}

#[tokio::test]
async fn phase_a_review_fixes_hold() {
    gates::phase_a_review_fixes().await;
}
