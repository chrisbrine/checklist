//! Live PG 19 regression test for CL-938 Bug B: incremental checks request closed/resolved
//! items even when `link.filters.include_closed == false`, emitting exact 1 close-elsewhere
//! activity note for already-linked items while skipping unlinked closed items (`skipped_closed`,
//! zero Draft tickets created).

use checklist_integration_core::{FakeItemRecord, FakeSourceConfig, NormalizedExternalState};
use checklist_store_integrations::ExternalItemDisposition;
use time::{Duration, OffsetDateTime};

use crate::support::{
    TestHarness,
    sources::{TEST_HOST, TEST_PROVIDER, mock_item, mock_scope, valid_token_behavior},
};

fn source_cfg(scope: &str, items: Vec<FakeItemRecord>) -> FakeSourceConfig {
    let mut cfg = FakeSourceConfig::default();
    cfg.credentials
        .insert("tok_inc_ok".into(), valid_token_behavior("inc-bot"));
    cfg.scopes.push(mock_scope(scope));
    cfg.items.insert(scope.into(), items);
    cfg
}

#[checklist_test_pg::integration_test]
async fn stale_open_listing_cannot_import_a_resolved_or_ignored_issue() {
    use NormalizedExternalState::{Ignored, Open, Resolved};
    let scope = "acme/stale-open";
    let now = OffsetDateTime::now_utc() - Duration::hours(1);
    let items = |offset| {
        vec![mock_item(
            scope,
            "42",
            Open,
            now + Duration::minutes(offset),
        )]
    };
    let (fx, src, runtime, _) =
        TestHarness::start_swappable_runtime(scope, items(0), "tok_inc_ok", "inc-bot").await;
    for (offset, state) in [(1, Resolved), (2, Ignored)] {
        src.replace(source_cfg(scope, items(offset)));
        src.change_before_fetch(state);
        assert_eq!(fx.run_global_check(&runtime).await, (0, 1, 0));
        let row = fx
            .store
            .lookup_latest_external_item(TEST_PROVIDER, TEST_HOST, scope, "42")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.disposition, ExternalItemDisposition::SkippedClosed);
        assert!(row.task_id.is_none());
    }
    src.replace(source_cfg(scope, items(3)));
    assert_eq!(fx.run_global_check(&runtime).await, (1, 0, 0));
    assert_eq!(fx.run_global_check(&runtime).await, (0, 1, 0));
    fx.teardown().await;
}

#[checklist_test_pg::integration_test]
async fn incremental_check_emits_close_elsewhere_for_linked_item_and_skips_unlinked_closed() {
    let t0 = OffsetDateTime::now_utc() - Duration::hours(1);
    let scope = "acme/inc-closed-repo";
    let (fx, src, runtime, link_id) = TestHarness::start_swappable_runtime(
        scope,
        vec![
            mock_item(scope, "50", NormalizedExternalState::Open, t0),
            mock_item(scope, "49", NormalizedExternalState::Closed, t0),
        ],
        "tok_inc_ok",
        "inc-bot",
    )
    .await;

    // Check 1 (initial, since_timestamp=None): keeps include_closed=false, imports only open #50.
    assert_eq!(fx.run_global_check(&runtime).await, (1, 0, 0));
    assert_eq!(src.recorded_include_closed(), vec![false]);
    let task50 = fx
        .store
        .lookup_latest_external_item(TEST_PROVIDER, TEST_HOST, scope, "50")
        .await
        .unwrap()
        .expect("item #50 imported")
        .task_id
        .expect("task for #50");
    assert!(
        fx.store
            .lookup_latest_external_item(TEST_PROVIDER, TEST_HOST, scope, "49")
            .await
            .unwrap()
            .is_none()
    );

    // Externally close linked #50 AND add brand-new unlinked closed #51 at t1 > t0.
    let t1 = t0 + Duration::minutes(10);
    src.replace(source_cfg(
        scope,
        vec![
            mock_item(scope, "50", NormalizedExternalState::Closed, t1),
            mock_item(scope, "51", NormalizedExternalState::Closed, t1),
        ],
    ));

    // Check 2 (incremental): requests include_closed=true while link keeps false.
    assert_eq!(fx.run_global_check(&runtime).await, (0, 2, 0));
    assert_eq!(src.recorded_include_closed(), vec![false, true]);
    assert!(
        !fx.store
            .get_link(&link_id)
            .await
            .unwrap()
            .filters
            .include_closed
    );
    assert_close_elsewhere_and_skip_invariants(&fx, scope, &task50).await;

    // Check 3 (repeat incremental): zero duplicate notes and zero new Drafts.
    assert_eq!(fx.run_global_check(&runtime).await, (0, 2, 0));
    assert_eq!(fx.ticket_activity_notes(&task50).await.len(), 1);
    fx.teardown().await;
}

async fn assert_close_elsewhere_and_skip_invariants(fx: &TestHarness, scope: &str, task50: &str) {
    let notes = fx.ticket_activity_notes(task50).await;
    assert_eq!(notes.len(), 1, "expected exact 1 close-elsewhere note");
    assert!(notes[0].contains("closed elsewhere"), "note: {}", notes[0]);

    let item51 = fx
        .store
        .lookup_latest_external_item(TEST_PROVIDER, TEST_HOST, scope, "51")
        .await
        .unwrap()
        .expect("unlinked closed #51 recorded as skipped");
    assert_eq!(item51.disposition, ExternalItemDisposition::SkippedClosed);
    assert!(item51.task_id.is_none());

    let total_tickets: i64 = sqlx::query_scalar(
        "SELECT count(*)::bigint FROM checklist.tickets WHERE project_id = 'proj-alpha'",
    )
    .fetch_one(&fx.pool)
    .await
    .unwrap();
    assert_eq!(total_tickets, 1, "zero Drafts for unlinked closed item");
}
