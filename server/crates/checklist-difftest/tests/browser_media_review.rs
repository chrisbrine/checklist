//! CL-893 end-to-end integration tests for browser & owner-web Media review reads,
//! decided/example picture access, SSE notifications, batched SQL budgets, and mutation refusals.

pub(crate) use checklist_difftest_support::browser::caching_fixture as caching_fixture;
#[path = "browser_support/checked_reads.rs"]
mod checked_reads;
pub use checklist_difftest_support::identity as fixtures;
pub use checklist_difftest_support::browser::net as net;
pub use checklist_difftest_support::browser::reader as reader;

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
use tokio::sync::{Mutex as AsyncMutex, OnceCell};

pub(crate) use caching_fixture::shared_ro_runtime as shared_rt;

pub(crate) struct SharedCoreFixture {
    pub(crate) f: Fixture,
    pub(crate) reader: reader::Reader,
    pub(crate) http: Http,
    pub(crate) _run: net::Running,
    pub(crate) sel: String,
}

pub(crate) async fn shared_core_ro() -> &'static SharedCoreFixture {
    static CORE: OnceCell<SharedCoreFixture> = OnceCell::const_new();
    CORE.get_or_init(|| async {
        let f = Fixture::new().await;
        f.store.prepare_event_window().await.unwrap();
        seed::ensure_ticket_scaffolding(&f.pool, PROJECT).await;
        seed::insert_ticket(&f.pool, PROJECT, "t-link", "MD-10", "Linked task").await;
        core_seed::seed_core_scenario(&f).await;
        let reader = reader::enroll_all(&f).await;
        let (http, run) = Http::with_options(&f, None, true).await;
        let sel = browser_selector::encode(PROJECT).unwrap();
        SharedCoreFixture {
            f,
            reader,
            http,
            _run: run,
            sel,
        }
    })
    .await
}

pub(crate) async fn shared_budget_ro() -> &'static (
    caching_fixture::MeasuredFixture,
    AsyncMutex<()>,
) {
    static RO: OnceCell<(caching_fixture::MeasuredFixture, AsyncMutex<()>)> = OnceCell::const_new();
    RO.get_or_init(|| async { (caching_fixture::MeasuredFixture::new().await, AsyncMutex::new(())) })
        .await
}

#[checklist_test_pg::pg_test]
fn browser_and_owner_web_media_review_parity_security_filters_and_refusals() {
    shared_rt().block_on(async {
        let env = shared_core_ro().await;
        core_checks::check_seven_routes_parity_and_no_private_fields(
            &env.http,
            &env.f,
            &env.reader,
            &env.sel,
        )
        .await;
        core_checks::check_etags_and_cross_round_non_collision(&env.http, &env.reader, &env.sel)
            .await;
        core_checks::check_truncation_and_advice(&env.http, &env.reader, &env.sel).await;
        core_checks::check_filters_grouping_and_comma_match(&env.http, &env.reader, &env.sel).await;
        core_checks::check_longest_filter_and_oversized_refusal(
            &env.http,
            &env.f,
            &env.reader,
            &env.sel,
        )
        .await;
        core_checks::check_every_media_command_refused_for_browser(&env.http, &env.reader).await;
    });
}

#[checklist_test_pg::pg_test]
fn browser_media_review_scope_refusals_and_revocation() {
    shared_rt().block_on(async {
        let env = shared_core_ro().await;
        core_checks::check_scope_refusals_and_revocation(&env.f, &env.http, &env.sel).await;
    });
}

#[checklist_test_pg::pg_test]
async fn header_receipts_directions_and_ticket_visibility() {
    header_and_tickets::run_header_and_tickets().await;
}

#[checklist_test_pg::pg_test]
async fn decided_example_pictures_and_sse_notifications() {
    originals_and_sse::run_originals_and_sse().await;
}

#[checklist_test_pg::pg_test]
fn approved_examples_window_parity_and_constant_statement_budgets() {
    shared_rt().block_on(async {
        let (m, lock) = shared_budget_ro().await;
        let _guard = lock.lock().await;
        examples_and_budgets::run_examples_and_budgets(m).await;
    });
}

#[checklist_test_pg::pg_test]
async fn rework_retained_holds_approval_directions_hidden_tickets_and_media_only_pictures() {
    rework_security::run_rework_security().await;
}

#[checklist_test_pg::pg_test]
fn rework_batched_drafts_65_hop_examples_window_edges_and_escaped_item_texts() {
    shared_rt().block_on(async {
        let (m, lock) = shared_budget_ro().await;
        let _guard = lock.lock().await;
        rework_budgets::run_rework_budgets(m).await;
    });
}
