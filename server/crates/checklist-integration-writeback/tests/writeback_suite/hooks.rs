//! Disposable PG 19 tests for Phase 2 transactional hooks (`CL-749`).

use checklist_integration_core::{ExternalActionKind, NormalizedExternalState, ResolvePreference};
use checklist_integration_writeback::{
    StatusTransitionEvent, WriteBackConfig, enqueue_done_for_manifest,
    enqueue_for_status_transitions, review_context_external_cards,
};
use checklist_store_integrations::ActionOutboxState;
use serde_json::json;
use sqlx::PgConnection;

use super::fake_edge::{build_test_harness, test_scope};
use super::fixture::{PgFixture, assert_single_open_github_card};

#[checklist_test_pg::integration_test]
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

#[checklist_test_pg::integration_test]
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

#[checklist_test_pg::integration_test]
async fn native_base_revision_manifest_drives_fixed_in_sha_and_sentry_in_commit() {
    let fx = PgFixture::open().await;
    let (_, exec, worker) =
        build_test_harness(&fx, "acme/native", &["701"], "acme/native-web", &["S-701"]);
    let (gh_task, sentry_task) = seed_native_sha_tasks(&fx).await;

    let sha = "0123456789abcdef0123456789abcdef01234567";
    let native_manifest = json!({
        "evidence": {
            "kind": "source",
            "source_capture": {
                "format": "checklist.source_capture.v1",
                "base_revision": sha,
                "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            }
        }
    });
    let mut tx = fx.pool.begin().await.unwrap();
    let gh_done = enqueue_done_for_manifest(&mut tx, "proj-a", &gh_task, 3, &native_manifest, None)
        .await
        .unwrap();
    let sentry_done =
        enqueue_done_for_manifest(&mut tx, "proj-a", &sentry_task, 3, &native_manifest, None)
            .await
            .unwrap();
    tx.commit().await.unwrap();

    assert_eq!(
        (
            gh_done.enqueued[0].commit_sha.as_deref(),
            gh_done.enqueued[0].comment_body.as_str(),
            sentry_done.enqueued[0].commit_sha.as_deref(),
            sentry_done.enqueued[0].action_kind,
        ),
        (
            Some(sha),
            "Fixed in 0123456.",
            Some(sha),
            ExternalActionKind::Resolve
        )
    );

    let drained = worker.drain_once().await.unwrap();
    assert_eq!((drained.leased, drained.applied), (2, 2));
    assert_native_sha_delivered(&exec).await;
    fx.teardown().await;
}

async fn seed_native_sha_tasks(fx: &PgFixture) -> (String, String) {
    let mut sentry_cfg = WriteBackConfig::default();
    sentry_cfg.resolve_preference = Some(ResolvePreference::InCommit);
    let specs = [
        (
            "github",
            "github.com",
            "acme/native",
            WriteBackConfig::default(),
            "701",
            "acme/native#701",
            "https://github.com/acme/native/issues/701",
        ),
        (
            "sentry",
            "sentry.io",
            "acme/native-web",
            sentry_cfg,
            "S-701",
            "NAT-701",
            "https://sentry.io/issues/S-701",
        ),
    ];
    let mut tasks = Vec::new();
    for (prov, host, scope, cfg, ext_id, key, url) in specs {
        let (_, link) = fx.seed_link(prov, host, scope, &cfg).await;
        tasks.push(fx.import_item(&link, ext_id, key, url).await.0);
    }
    (tasks.remove(0), tasks.remove(0))
}

async fn assert_native_sha_delivered(exec: &super::fake_edge::FakeEdgeExecutor) {
    let gh_item = exec
        .fetch_item("github", &test_scope("github.com", "acme/native"), "701")
        .await;
    assert_eq!(gh_item.normalized_state, NormalizedExternalState::Closed);
    assert!(
        gh_item.comments[0]
            .body_markdown
            .contains("Fixed in 0123456.")
    );
    let sentry_item = exec
        .fetch_item(
            "sentry",
            &test_scope("sentry.io", "acme/native-web"),
            "S-701",
        )
        .await;
    assert_eq!(
        sentry_item.normalized_state,
        NormalizedExternalState::Resolved
    );
    assert!(
        sentry_item.comments[0]
            .body_markdown
            .contains("Fixed in 0123456.")
    );
}

#[checklist_test_pg::integration_test]
async fn human_approval_done_tx_enqueues_writeback_atomically() {
    let fx = PgFixture::open().await;
    let (_, exec, worker) = build_test_harness(&fx, "acme/human", &["801"], "acme/s", &[]);
    let (_, link_id) = fx
        .seed_link(
            "github",
            "github.com",
            "acme/human",
            &WriteBackConfig::default(),
        )
        .await;
    let (task_id, _) = fx
        .import_item(
            &link_id,
            "801",
            "acme/human#801",
            "https://github.com/acme/human/issues/801",
        )
        .await;

    let manifest = json!({
        "external_note": "Approved release fix for UTF-8 parsing per RFC-9110.",
        "evidence": {
            "kind": "artifact",
            "artifact_refs": []
        }
    });
    let mut tx = fx.pool.begin().await.unwrap();
    let new_rev: i64 = sqlx::query_scalar(
        "UPDATE checklist.tickets
         SET status_id = 'proj-a-st-d', revision = revision + 1, updated_at = statement_timestamp()
         WHERE project_id = 'proj-a' AND id = $1
         RETURNING revision::bigint",
    )
    .bind(&task_id)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    let out = enqueue_done_for_manifest(&mut tx, "proj-a", &task_id, new_rev, &manifest, None)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(out.enqueued.len(), 1);
    assert_eq!(
        out.enqueued[0].action_kind,
        ExternalActionKind::CloseCompleted
    );

    let drained = worker.drain_once().await.unwrap();
    assert_eq!((drained.leased, drained.applied), (1, 1));
    let gh_item = exec
        .fetch_item("github", &test_scope("github.com", "acme/human"), "801")
        .await;
    assert_eq!(gh_item.normalized_state, NormalizedExternalState::Closed);
    assert!(
        gh_item.comments[0]
            .body_markdown
            .contains("Approved release fix for UTF-8 parsing per RFC-9110.")
    );
    fx.teardown().await;
}

#[checklist_test_pg::integration_test]
async fn stale_provider_link_does_not_block_done_or_authorize_a_write() {
    let fx = PgFixture::open().await;
    let (_, link) = fx
        .seed_link(
            "retired",
            "retired.test",
            "old",
            &WriteBackConfig::default(),
        )
        .await;
    let (task, _) = fx
        .import_item(&link, "17", "OLD-17", "https://retired.test/old/17")
        .await;
    let mut tx = fx.pool.begin().await.unwrap();
    let outcome = enqueue_done_for_manifest(&mut tx, "proj-a", &task, 4, &json!({}), None)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert!(outcome.enqueued.is_empty());
    assert_eq!(outcome.skipped_receipts.len(), 1);
    assert_eq!(
        outcome.skipped_receipts[0].state,
        ActionOutboxState::Skipped
    );
    fx.teardown().await;
}
