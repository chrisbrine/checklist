//! CL-893 end-to-end integration tests for browser & owner-web Media review reads,
//! decided/example picture access, SSE notifications, batched SQL budgets, and mutation refusals.

#[path = "browser_reader_m2/caching_fixture.rs"]
mod caching_fixture;
#[path = "browser_support/checked_reads.rs"]
mod checked_reads;
#[path = "identity_support/agent.rs"]
pub mod fixtures;
#[path = "browser_reader/net.rs"]
pub mod net;
#[path = "browser_reader/reader.rs"]
pub mod reader;

#[path = "browser_media_review/core_checks.rs"]
mod core_checks;
#[path = "browser_media_review/core_seed.rs"]
mod core_seed;
#[path = "browser_media_review/examples_and_budgets.rs"]
mod examples_and_budgets;
#[path = "browser_media_review/examples_heavy_seed.rs"]
mod examples_heavy_seed;
#[path = "browser_media_review/examples_seed.rs"]
mod examples_seed;
#[path = "browser_media_review/header_and_tickets.rs"]
mod header_and_tickets;
#[path = "browser_media_review/originals_and_sse.rs"]
mod originals_and_sse;
#[path = "browser_media_review/originals_seed.rs"]
mod originals_seed;
#[path = "browser_media_review/rework_budgets.rs"]
mod rework_budgets;
#[path = "browser_media_review/rework_security.rs"]
mod rework_security;
#[path = "browser_media_review/rework_security_seed.rs"]
mod rework_security_seed;
#[path = "browser_media_review/seed.rs"]
mod seed;

use checklist_domain::browser_selector;
use fixtures::{Fixture, PROJECT};
use net::Http;
use reader::{LOGIN, ORIGIN, Reader};

#[tokio::test]
async fn browser_and_owner_web_media_review_parity_security_filters_and_refusals() {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    seed::ensure_ticket_scaffolding(&f.pool, PROJECT).await;
    seed::insert_ticket(&f.pool, PROJECT, "t-link", "MD-10", "Linked task").await;
    core_seed::seed_core_scenario(&f).await;

    let reader = reader::enroll_all(&f).await;
    let (http, _run) = Http::with_options(&f, None, true).await;
    let sel = browser_selector::encode(PROJECT).unwrap();

    core_checks::check_seven_routes_parity_and_no_private_fields(&http, &f, &reader, &sel).await;
    core_checks::check_etags_and_cross_round_non_collision(&http, &reader, &sel).await;
    core_checks::check_truncation_and_advice(&http, &reader, &sel).await;
    core_checks::check_filters_grouping_and_comma_match(&http, &reader, &sel).await;
    core_checks::check_longest_filter_and_oversized_refusal(&http, &f, &reader, &sel).await;
    core_checks::check_scope_refusals_and_revocation(&f, &http, &sel).await;
    core_checks::check_every_media_command_refused_for_browser(&http, &reader).await;
}

#[tokio::test]
async fn header_receipts_directions_and_ticket_visibility() {
    header_and_tickets::run_header_and_tickets().await;
}

#[tokio::test]
async fn decided_example_pictures_and_sse_notifications() {
    originals_and_sse::run_originals_and_sse().await;
}

#[tokio::test]
async fn approved_examples_window_parity_and_constant_statement_budgets() {
    examples_and_budgets::run_examples_and_budgets().await;
}

#[tokio::test]
async fn rework_retained_holds_approval_directions_hidden_tickets_and_media_only_pictures() {
    rework_security::run_rework_security().await;
}

#[tokio::test]
async fn rework_batched_drafts_65_hop_examples_window_edges_and_escaped_item_texts() {
    rework_budgets::run_rework_budgets().await;
}
