//! End-to-end PG 19 regression tests covering:
//! 1. Multi-generation regression tracking (`f-2`: gen 0 -> gen 1 activity routing,
//!    post-regression deduplication, and gen 1 -> gen 2 second regression).
//! 2. Multi-item per-ticket activity batching (`CL-750`: two linked external items on
//!    one open ticket coalesce into ONE activity note per check run).

use checklist_integration_core::{
    ExternalActor, ExternalComment, ExternalVisibility, FakeItemRecord, FakeSourceConfig,
    NormalizedExternalState,
};
use checklist_store_integrations::{
    ExternalItemIdentity, LinkExistingTicketInput, record_item_checklist_close,
};
use time::{Duration, OffsetDateTime};

use crate::support::{
    TestHarness,
    sources::{TEST_HOST, TEST_PROVIDER, mock_item, mock_scope, valid_token_behavior},
};

fn single_item_cfg(scope: &str, items: Vec<FakeItemRecord>) -> FakeSourceConfig {
    let mut cfg = FakeSourceConfig::default();
    cfg.credentials
        .insert("tok_reg_ok".into(), valid_token_behavior("reg-bot"));
    cfg.scopes.push(mock_scope(scope));
    cfg.items.insert(scope.into(), items);
    cfg
}

fn make_reg_item(
    scope: &str,
    id: &str,
    ts: OffsetDateTime,
    regressed: bool,
    comment: Option<(&str, &str)>,
) -> FakeItemRecord {
    let mut rec = mock_item(scope, id, NormalizedExternalState::Open, ts);
    rec.item.regression_of_resolved = regressed;
    if let Some((cid, body)) = comment {
        rec.item.comments.push(ExternalComment {
            external_comment_id: cid.into(),
            author: ExternalActor {
                handle: "alice".into(),
                display_name: Some("Alice".into()),
                is_bot: false,
            },
            body_markdown: body.into(),
            checklist_marker: None,
            created_at: ts,
            updated_at: Some(ts),
        });
    }
    rec
}

async fn mark_item_resolved(fx: &TestHarness, item_id: &str) {
    let mut tx = fx.pool.begin().await.unwrap();
    record_item_checklist_close(&mut tx, item_id, None, true)
        .await
        .expect("mark item checklist resolved");
    tx.commit().await.unwrap();
}

async fn latest_gen_item(
    fx: &TestHarness,
    scope: &str,
    external_id: &str,
    expected_gen: i32,
) -> checklist_store_integrations::ExternalItemRecord {
    let rec = fx
        .store
        .lookup_latest_external_item(TEST_PROVIDER, TEST_HOST, scope, external_id)
        .await
        .unwrap()
        .expect("external item present");
    assert_eq!(rec.identity.regression_generation, expected_gen);
    rec
}

#[checklist_test_pg::integration_test]
async fn regression_generations_route_activity_to_gen1_and_detect_gen2_regression() {
    let t0 = OffsetDateTime::now_utc() - Duration::hours(1);
    let scope = "acme/reg-repo";
    let (fx, src, runtime, _link_id) = TestHarness::start_swappable_runtime(
        scope,
        vec![make_reg_item(scope, "42", t0, false, None)],
        "tok_reg_ok",
        "reg-bot",
    )
    .await;

    assert_eq!(fx.run_global_check(&runtime).await, (1, 0, 0));
    let gen0 = latest_gen_item(&fx, scope, "42", 0).await;
    let task0 = gen0.task_id.clone().expect("gen 0 task");
    mark_item_resolved(&fx, &gen0.id).await;

    // Gen 0 -> Gen 1 regression creates a new Draft ticket (generation 1).
    let t1 = t0 + Duration::minutes(10);
    src.replace(single_item_cfg(
        scope,
        vec![make_reg_item(scope, "42", t1, true, None)],
    ));
    assert_eq!(fx.run_global_check(&runtime).await, (1, 0, 0));
    let gen1 = latest_gen_item(&fx, scope, "42", 1).await;
    let task1 = gen1.task_id.clone().expect("gen 1 task");
    assert_ne!(task1, task0);

    // Repeat run with regression_of_resolved still true must deduplicate (no infinite re-intake).
    assert_eq!(fx.run_global_check(&runtime).await, (0, 1, 0));

    // Activity update after gen 1 routes to task1 (NOT resolved task0).
    let t2 = t0 + Duration::minutes(20);
    src.replace(single_item_cfg(
        scope,
        vec![make_reg_item(
            scope,
            "42",
            t2,
            true,
            Some(("c-gen1", "Still crashing on staging")),
        )],
    ));
    assert_eq!(fx.run_global_check(&runtime).await, (0, 1, 0));
    assert!(fx.ticket_activity_notes(&task0).await.is_empty());
    let task1_notes = fx.ticket_activity_notes(&task1).await;
    assert_eq!(task1_notes.len(), 1);
    assert!(task1_notes[0].contains("Still crashing on staging"));

    // Gen 1 -> Gen 2 second regression allocates generation 2 cleanly.
    mark_item_resolved(&fx, &gen1.id).await;
    let t3 = t0 + Duration::minutes(30);
    src.replace(single_item_cfg(
        scope,
        vec![make_reg_item(scope, "42", t3, true, None)],
    ));
    assert_eq!(fx.run_global_check(&runtime).await, (1, 0, 0));
    let gen2 = latest_gen_item(&fx, scope, "42", 2).await;
    assert_ne!(gen2.task_id.as_deref(), Some(task1.as_str()));
    fx.teardown().await;
}

#[checklist_test_pg::integration_test]
async fn multi_item_ticket_activity_batches_into_single_coalesced_note_per_run() {
    let t0 = OffsetDateTime::now_utc() - Duration::hours(1);
    let scope = "acme/batch-repo";
    let (fx, src, runtime, link_id) = TestHarness::start_swappable_runtime(
        scope,
        vec![make_reg_item(scope, "10", t0, false, None)],
        "tok_reg_ok",
        "reg-bot",
    )
    .await;

    assert_eq!(fx.run_global_check(&runtime).await, (1, 0, 0));
    let item10 = fx
        .store
        .lookup_latest_external_item(TEST_PROVIDER, TEST_HOST, scope, "10")
        .await
        .unwrap()
        .expect("item 10");
    let shared_task = item10.task_id.clone().expect("shared task");

    fx.store
        .link_existing_ticket(&LinkExistingTicketInput {
            identity: ExternalItemIdentity {
                provider_id: TEST_PROVIDER.into(),
                host: TEST_HOST.into(),
                external_scope: scope.into(),
                external_id: "11".into(),
                regression_generation: 0,
            },
            external_key: format!("{scope}#11"),
            short_ref: "#11".into(),
            url: format!("https://{TEST_HOST}/{scope}/issues/11"),
            project_id: "proj-alpha".into(),
            link_id: Some(link_id),
            task_id: shared_task.clone(),
            normalized_state: NormalizedExternalState::Open,
            state_label: "Open".into(),
            visibility: ExternalVisibility::Private,
            counts: None,
            last_external_updated_at: Some(t0),
            observed_at: t0,
            content_sha256: [7_u8; 32],
        })
        .await
        .expect("link second item to shared ticket");

    let t1 = t0 + Duration::minutes(15);
    src.replace(single_item_cfg(
        scope,
        vec![
            make_reg_item(scope, "10", t1, false, Some(("c-10", "Update on ten"))),
            make_reg_item(scope, "11", t1, false, Some(("c-11", "Update on eleven"))),
        ],
    ));
    assert_eq!(fx.run_global_check(&runtime).await, (0, 2, 0));

    let notes = fx.ticket_activity_notes(&shared_task).await;
    assert_eq!(notes.len(), 1, "two items must coalesce into ONE note");
    assert!(notes[0].contains(&format!("{scope}#10")));
    assert!(notes[0].contains(&format!("{scope}#11")));
    fx.teardown().await;
}
