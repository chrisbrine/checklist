//! Disposable PG 19 tests for Phase 2 transactional hooks (`CL-749`).

use checklist_integration_core::ExternalActionKind;
use checklist_integration_writeback::{
    StatusTransitionEvent, WriteBackConfig, enqueue_done_for_manifest,
    enqueue_for_status_transitions, review_context_external_cards,
};
use checklist_store_integrations::ActionOutboxState;
use serde_json::json;
use sqlx::PgConnection;

use super::fixture::{PgFixture, assert_single_open_github_card};

#[tokio::test]
async fn hooks_project_review_context_and_enqueue_done_cancel_reopen() {
    let fx = PgFixture::open().await;
    let (_, link_id) = fx
        .seed_link(
            "github",
            "github.com",
            "acme/hooks",
            &WriteBackConfig::default(),
        )
        .await;
    let (task_id, _) = fx
        .import_item(
            &link_id,
            "601",
            "acme/hooks#601",
            "https://github.com/acme/hooks/issues/601",
        )
        .await;

    let mut tx = fx.pool.begin().await.unwrap();
    assert_review_cards_and_done_hook(&mut tx, &task_id).await;
    assert_cancel_and_reopen_hooks(&mut tx, &task_id).await;
    tx.commit().await.unwrap();

    let history = fx
        .store
        .list_ticket_actions("proj-a", &task_id, 10)
        .await
        .unwrap();
    assert_eq!(history.len(), 3);
    assert_eq!(history[0].state, ActionOutboxState::Skipped);
    fx.teardown().await;
}

async fn assert_review_cards_and_done_hook(tx: &mut PgConnection, task_id: &str) {
    let cards = review_context_external_cards(tx, "proj-a", task_id)
        .await
        .unwrap();
    assert_single_open_github_card(&cards);

    let manifest = json!({
        "external_note": "Fixed deadlock in queue worker.",
        "evidence": { "source_capture": { "head_sha": "deadbeef1234567" } }
    });
    let done = enqueue_done_for_manifest(tx, "proj-a", task_id, 4, &manifest, None)
        .await
        .unwrap();
    assert_eq!(done.enqueued.len(), 1);
    assert_eq!(
        done.enqueued[0].action_kind,
        ExternalActionKind::CloseCompleted
    );
    assert_eq!(
        done.enqueued[0].comment_body,
        "Fixed deadlock in queue worker."
    );
    assert_eq!(
        done.enqueued[0].commit_sha.as_deref(),
        Some("deadbeef1234567")
    );
}

async fn assert_cancel_and_reopen_hooks(tx: &mut PgConnection, task_id: &str) {
    let cancel_count = enqueue_for_status_transitions(
        tx,
        "proj-a",
        &[StatusTransitionEvent {
            task_id,
            revision: 5,
            from_status_id: "proj-a-st-q",
            to_status_id: "proj-a-st-c",
        }],
    )
    .await
    .unwrap();
    assert_eq!(cancel_count, 1);

    let reopen_count = enqueue_for_status_transitions(
        tx,
        "proj-a",
        &[StatusTransitionEvent {
            task_id,
            revision: 6,
            from_status_id: "proj-a-st-c",
            to_status_id: "proj-a-st-q",
        }],
    )
    .await
    .unwrap();
    assert_eq!(reopen_count, 1);
}

#[tokio::test]
async fn hooks_fast_path_for_tickets_without_external_items() {
    let fx = PgFixture::open().await;
    let mut tx = fx.pool.begin().await.unwrap();
    let cards = review_context_external_cards(&mut tx, "proj-a", "unlinked-task")
        .await
        .unwrap();
    assert!(cards.is_empty());
    let done = enqueue_done_for_manifest(&mut tx, "proj-a", "unlinked-task", 2, &json!({}), None)
        .await
        .unwrap();
    assert!(done.enqueued.is_empty());
    let moved = enqueue_for_status_transitions(
        &mut tx,
        "proj-a",
        &[StatusTransitionEvent {
            task_id: "unlinked-task",
            revision: 3,
            from_status_id: "proj-a-st-q",
            to_status_id: "proj-a-st-c",
        }],
    )
    .await
    .unwrap();
    assert_eq!(moved, 0);
    tx.commit().await.unwrap();
    fx.teardown().await;
}
