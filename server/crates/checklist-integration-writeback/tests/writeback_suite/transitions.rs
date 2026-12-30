//! Transactional transition tests: submit no-op, Done close/resolve, Cancel comment/close,
//! Reopen undo-only-own-actions, and rollback atomicity (`CL-749`, §6.1–§6.2).

use checklist_integration_core::{
    ActionReceiptState, ExternalActionKind, IntegrationProviderRegistry, NormalizedExternalState,
    ResolvePreference,
};
use checklist_integration_writeback::{
    TicketTransitionTarget, WriteBackConfig, WritebackEnqueueOutcome, WritebackTransitionInput,
    enqueue_writeback_for_transition,
};
use checklist_store_integrations::{ActionOutboxState, EditLinkInput};

use super::fake_edge::{build_test_harness, test_scope};
use super::fixture::PgFixture;

async fn commit_transition(
    fx: &PgFixture,
    registry: &IntegrationProviderRegistry,
    task_id: &str,
    rev: i64,
    target: TicketTransitionTarget,
    note_and_sha: (Option<&str>, Option<&str>),
) -> WritebackEnqueueOutcome {
    let mut tx = fx.pool.begin().await.unwrap();
    let out = enqueue_writeback_for_transition(
        &mut tx,
        registry,
        &WritebackTransitionInput {
            store_incarnation: fx.identity.incarnation,
            project_id: "proj-a",
            task_id,
            transition_revision: rev,
            target,
            external_note: note_and_sha.0,
            commit_sha: note_and_sha.1,
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    out
}

#[checklist_test_pg::integration_test]
async fn submit_changes_nothing_and_done_after_review_closes_and_resolves() {
    let fx = PgFixture::open().await;
    let (reg, exec, worker) = build_test_harness(&fx, "acme/app", &["101"], "acme/web", &["S-1"]);
    let (gh_task, sentry_task) = seed_done_test_items(&fx).await;

    let rev_out = commit_transition(
        &fx,
        &reg,
        &gh_task,
        2,
        TicketTransitionTarget::Review,
        (Some("Fixed parser crash."), Some("deadbeef12345")),
    )
    .await;
    assert!(rev_out.enqueued.is_empty());
    assert_eq!(exec.call_count(), 0);
    assert_unreviewed_done_refused(&fx, &reg, &gh_task).await;

    let gh_done = commit_transition(
        &fx,
        &reg,
        &gh_task,
        4,
        TicketTransitionTarget::Done {
            review_passed: true,
        },
        (
            Some("Fixed null-pointer panic on startup."),
            Some("abcdef1234567"),
        ),
    )
    .await;
    let sentry_done = commit_transition(
        &fx,
        &reg,
        &sentry_task,
        4,
        TicketTransitionTarget::Done {
            review_passed: true,
        },
        (None, Some("1234567890abcdef")),
    )
    .await;
    assert_eq!(
        gh_done.enqueued[0].action_kind,
        ExternalActionKind::CloseCompleted
    );
    assert_eq!(
        sentry_done.enqueued[0].action_kind,
        ExternalActionKind::Resolve
    );

    let drained = worker.drain_once().await.unwrap();
    assert_eq!((drained.leased, drained.applied), (2, 2));
    assert_done_external_state(&fx, &exec, &sentry_task).await;
    fx.teardown().await;
}

async fn seed_done_test_items(fx: &PgFixture) -> (String, String) {
    let (_, gh_link) = fx
        .seed_link(
            "github",
            "github.com",
            "acme/app",
            &WriteBackConfig::default(),
        )
        .await;
    let mut sentry_cfg = WriteBackConfig::default();
    sentry_cfg.resolve_preference = Some(ResolvePreference::InCommit);
    let (_, sentry_link) = fx
        .seed_link("sentry", "sentry.io", "acme/web", &sentry_cfg)
        .await;
    let (gh_task, _) = fx
        .import_item(
            &gh_link,
            "101",
            "acme/app#101",
            "https://github.com/acme/app/issues/101",
        )
        .await;
    let (sentry_task, _) = fx
        .import_item(&sentry_link, "S-1", "WEB-1", "https://sentry.io/issues/S-1")
        .await;
    (gh_task, sentry_task)
}

async fn assert_unreviewed_done_refused(
    fx: &PgFixture,
    registry: &IntegrationProviderRegistry,
    task_id: &str,
) {
    let mut tx = fx.pool.begin().await.unwrap();
    let err = enqueue_writeback_for_transition(
        &mut tx,
        registry,
        &WritebackTransitionInput {
            store_incarnation: fx.identity.incarnation,
            project_id: "proj-a",
            task_id,
            transition_revision: 3,
            target: TicketTransitionTarget::Done {
                review_passed: false,
            },
            external_note: None,
            commit_sha: None,
        },
    )
    .await
    .unwrap_err();
    tx.rollback().await.unwrap();
    assert_eq!(err.code(), "INVALID_TRANSITION");
}

async fn assert_done_external_state(
    fx: &PgFixture,
    exec: &super::fake_edge::FakeEdgeExecutor,
    sentry_task: &str,
) {
    let gh_item = exec
        .fetch_item("github", &test_scope("github.com", "acme/app"), "101")
        .await;
    assert_eq!(gh_item.normalized_state, NormalizedExternalState::Closed);
    assert_eq!(gh_item.state_reason.as_deref(), Some("completed"));
    assert_eq!(gh_item.comments.len(), 1);
    assert!(
        gh_item.comments[0]
            .body_markdown
            .contains("Fixed null-pointer panic on startup.")
    );

    let sentry_item = exec
        .fetch_item("sentry", &test_scope("sentry.io", "acme/web"), "S-1")
        .await;
    assert_eq!(
        sentry_item.normalized_state,
        NormalizedExternalState::Resolved
    );
    assert_eq!(sentry_item.comments.len(), 1);
    assert!(
        sentry_item.comments[0]
            .body_markdown
            .contains("Fixed in 1234567.")
    );
    let stored = fx
        .store
        .list_ticket_external_items("proj-a", sentry_task)
        .await
        .unwrap();
    assert!(stored[0].checklist_resolved_at.is_some());
    assert!(stored[0].checklist_closed_by_action_id.is_some());
}

type TestWorker =
    checklist_integration_writeback::WritebackOutboxWorker<super::fake_edge::FakeEdgeExecutor>;

#[checklist_test_pg::integration_test]
async fn cancel_comments_or_closes_and_reopen_undoes_only_own_actions() {
    let fx = PgFixture::open().await;
    let (reg, exec, worker) =
        build_test_harness(&fx, "acme/cancel", &["201", "202"], "acme/s", &[]);
    let (_, link_id) = fx
        .seed_link(
            "github",
            "github.com",
            "acme/cancel",
            &WriteBackConfig::default(),
        )
        .await;
    let (t_comment, _) = fx
        .import_item(
            &link_id,
            "201",
            "acme/cancel#201",
            "https://github.com/acme/cancel/issues/201",
        )
        .await;
    let (t_close, _) = fx
        .import_item(
            &link_id,
            "202",
            "acme/cancel#202",
            "https://github.com/acme/cancel/issues/202",
        )
        .await;
    let scope = test_scope("github.com", "acme/cancel");

    let env = CancelEnv {
        fx: &fx,
        reg: &reg,
        exec: &exec,
        worker: &worker,
    };
    assert_comment_cancel_and_skipped_reopen(&env, &t_comment, &scope).await;
    enable_close_on_cancel(&fx, &link_id).await;
    assert_close_cancel_and_reopen(&env, &t_close, &scope).await;
    fx.teardown().await;
}

struct CancelEnv<'a> {
    fx: &'a PgFixture,
    reg: &'a IntegrationProviderRegistry,
    exec: &'a super::fake_edge::FakeEdgeExecutor,
    worker: &'a TestWorker,
}

async fn transition_and_drain(
    env: &CancelEnv<'_>,
    task_id: &str,
    rev: i64,
    target: TicketTransitionTarget,
) -> WritebackEnqueueOutcome {
    let out = commit_transition(env.fx, env.reg, task_id, rev, target, (None, None)).await;
    env.worker.drain_once().await.unwrap();
    out
}

async fn assert_comment_cancel_and_skipped_reopen(
    env: &CancelEnv<'_>,
    task_id: &str,
    scope: &checklist_integration_core::ExternalScope,
) {
    transition_and_drain(env, task_id, 2, TicketTransitionTarget::Canceled).await;
    let item = env.exec.fetch_item("github", scope, "201").await;
    assert_eq!(item.normalized_state, NormalizedExternalState::Open);
    assert_eq!(item.comments.len(), 1);

    let calls_before = env.exec.call_count();
    let skipped = commit_transition(
        env.fx,
        env.reg,
        task_id,
        3,
        TicketTransitionTarget::Reopened,
        (None, None),
    )
    .await;
    assert!(skipped.enqueued.is_empty());
    assert_eq!(
        skipped.skipped_receipts[0].state,
        ActionOutboxState::Skipped
    );
    assert_eq!(
        skipped.skipped_receipts[0].receipt.as_ref().unwrap().state,
        ActionReceiptState::Skipped
    );
    assert_eq!(env.worker.drain_once().await.unwrap().leased, 0);
    assert_eq!(env.exec.call_count(), calls_before);
}

async fn assert_close_cancel_and_reopen(
    env: &CancelEnv<'_>,
    task_id: &str,
    scope: &checklist_integration_core::ExternalScope,
) {
    transition_and_drain(env, task_id, 2, TicketTransitionTarget::Canceled).await;
    let closed = env.exec.fetch_item("github", scope, "202").await;
    assert_eq!(closed.normalized_state, NormalizedExternalState::Closed);
    assert_eq!(closed.state_reason.as_deref(), Some("not_planned"));

    let reopen = transition_and_drain(env, task_id, 3, TicketTransitionTarget::Reopened).await;
    assert_eq!(reopen.enqueued[0].action_kind, ExternalActionKind::Reopen);
    let reopened = env.exec.fetch_item("github", scope, "202").await;
    assert_eq!(reopened.normalized_state, NormalizedExternalState::Open);
    let stored = env
        .fx
        .store
        .list_ticket_external_items("proj-a", task_id)
        .await
        .unwrap();
    assert!(stored[0].checklist_closed_by_action_id.is_none());
}

async fn enable_close_on_cancel(fx: &PgFixture, link_id: &str) {
    let link = fx.store.get_link(link_id).await.unwrap();
    let mut close_cfg = WriteBackConfig::default();
    close_cfg.close_on_cancel = true;
    fx.store
        .edit_link(&EditLinkInput {
            id: link.id,
            expected_revision: link.revision,
            epic_mode: None,
            epic_id: None,
            epic_name_template: None,
            filters: None,
            start_mode: None,
            write_back_config: Some(serde_json::to_value(&close_cfg).unwrap()),
            activity_notes_enabled: None,
            per_run_cap: None,
        })
        .await
        .unwrap();
}

#[checklist_test_pg::integration_test]
async fn outbox_row_rolls_back_atomically_when_transition_tx_aborts() {
    let fx = PgFixture::open().await;
    let (registry, _, _) = build_test_harness(&fx, "acme/atom", &["301"], "acme/s", &[]);
    let (_, link_id) = fx
        .seed_link(
            "github",
            "github.com",
            "acme/atom",
            &WriteBackConfig::default(),
        )
        .await;
    let (task_id, _) = fx
        .import_item(
            &link_id,
            "301",
            "acme/atom#301",
            "https://github.com/acme/atom/issues/301",
        )
        .await;

    let mut tx = fx.pool.begin().await.unwrap();
    let enq = enqueue_writeback_for_transition(
        &mut tx,
        &registry,
        &WritebackTransitionInput {
            store_incarnation: fx.identity.incarnation,
            project_id: "proj-a",
            task_id: &task_id,
            transition_revision: 2,
            target: TicketTransitionTarget::Done {
                review_passed: true,
            },
            external_note: None,
            commit_sha: Some("abcdef1"),
        },
    )
    .await
    .unwrap();
    assert_eq!(enq.enqueued.len(), 1);
    tx.rollback().await.unwrap();

    let rows = fx
        .store
        .list_ticket_actions("proj-a", &task_id, 20)
        .await
        .unwrap();
    assert!(rows.is_empty());
    fx.teardown().await;
}
