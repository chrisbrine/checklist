//! CL-712: compact reference index layouts proved against the production
//! `epic_incoming_refs` trigger on a disposable PostgreSQL 19 store. Each
//! layout is maintained by a shadow trigger in the same statements and must
//! match the oracle's edge sets, lookups and deletion decisions after every step.
//! CL-769 adds the production L3 layout and its importer, backfill and validation paths.
#[path = "reference_layout/fixture.rs"]
mod fixture;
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
