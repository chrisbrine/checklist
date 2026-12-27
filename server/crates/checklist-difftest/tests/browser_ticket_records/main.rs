//! Full PostgreSQL integration suite for `checklist-store-ticket-records` (CL-921 / CL-864 T8).

#[path = "../identity_support/agent.rs"]
pub mod fixtures;
#[path = "../browser_reader_m2/seed.rs"]
pub mod m2_seed;
#[path = "../browser_reader/net.rs"]
pub mod net;
#[path = "../browser_reader/reader.rs"]
pub mod reader;
#[path = "../browser_reader/seed.rs"]
pub mod seed;

use fixtures::Fixture;
use reader::{LOGIN, ORIGIN, Reader};

mod helpers;
mod pg_counter;
mod seed_records;
mod test_files_sources_batches;
mod test_notes_security;
mod test_reads;
mod test_statement_counts;

#[tokio::test]
async fn eleven_reads_gateway_owner_parity_caching_capabilities_and_privacy() {
    test_reads::run().await;
}

#[tokio::test]
async fn notes_and_deliveries_enforce_visible_note_uniform_404_and_agents_read() {
    test_notes_security::run().await;
}

#[tokio::test]
async fn earlier_files_sources_batches_and_health_projections() {
    test_files_sources_batches::run().await;
}

#[tokio::test]
async fn fixed_statement_counts_for_largest_submissions_and_pages() {
    test_statement_counts::run().await;
}
