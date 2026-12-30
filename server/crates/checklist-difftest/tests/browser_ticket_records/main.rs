//! Full PostgreSQL integration suite for `checklist-store-ticket-records` (CL-921 / CL-864 T8).

#[path = "../browser_support/mod.rs"]
mod browser_support;
pub use browser_support::{fixtures, net, reader, seed};
#[path = "../browser_reader_m2/seed.rs"]
pub mod m2_seed;
pub(crate) use checklist_difftest_support::browser::reads as reads;
#[path = "../browser_support/shared_pages.rs"]
mod shared_pages;

use fixtures::Fixture;

mod helpers;
mod pg_counter;
mod seed_records;
mod test_files_sources_batches;
mod test_notes_security;
mod test_reads;
mod test_statement_counts;

#[checklist_test_pg::pg_test]
async fn eleven_reads_gateway_owner_parity_caching_capabilities_and_privacy() {
    test_reads::run().await;
}

#[checklist_test_pg::pg_test]
async fn notes_and_deliveries_enforce_visible_note_uniform_404_and_agents_read() {
    test_notes_security::run().await;
}

#[checklist_test_pg::pg_test]
async fn earlier_files_sources_batches_and_health_projections() {
    test_files_sources_batches::run().await;
}

#[checklist_test_pg::pg_test]
async fn fixed_statement_counts_for_largest_submissions_and_pages() {
    test_statement_counts::run().await;
}
