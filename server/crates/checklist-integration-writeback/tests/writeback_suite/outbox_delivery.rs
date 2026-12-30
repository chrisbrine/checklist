//! Outbox delivery tests: retry with backoff & Retry-After, post-restore replay idempotency
//! (`already_applied_marker`), account vs link health isolation, and `task_context` ref projection.

use checklist_integration_core::{
    ActionAppliedVia, ActionReceiptState, ExternalActionKind, IntegrationProviderRegistry,
    IntegrationReasonCode,
};
use checklist_integration_edge::EdgeClientError;
use checklist_integration_writeback::{
    TicketTransitionTarget, WriteBackConfig, WritebackOutboxWorker, WritebackTransitionInput,
    enqueue_writeback_for_transition, load_ticket_external_cards, project_action_receipt,
};
use checklist_store_integrations::{
    ActionOutboxState, ActionTriggerEvent, ConnectionState, EnqueueActionInput, LinkHealthState,
};
use time::{Duration, OffsetDateTime};

use super::fake_edge::{FakeEdgeExecutor, build_test_harness, test_scope};
use super::fixture::{PgFixture, assert_single_open_github_card};

#[checklist_test_pg::integration_test]
async fn retries_with_backoff_and_never_double_posts_after_simulated_restore() {
    let fx = PgFixture::open().await;
    let (reg, exec, worker) = build_test_harness(&fx, "acme/retry", &["401"], "acme/s", &[]);
    let (conn_id, link_id) = fx
        .seed_link(
            "github",
            "github.com",
            "acme/retry",
            &WriteBackConfig::default(),
        )
        .await;
    let (task_id, item_id) = fx
        .import_item(
            &link_id,
            "401",
            "acme/retry#401",
            "https://github.com/acme/retry/issues/401",
        )
        .await;
    let (action_id, marker) =
        enqueue_done_with_note(&fx, &reg, &task_id, Some("Fixed retry edge case.")).await;
    let scope = test_scope("github.com", "acme/retry");

    assert_rate_limit_backoff_then_apply(&fx, &exec, &worker, &scope).await;
    simulate_restore_replay(
        &fx,
        &worker,
        (&action_id, &marker, &conn_id, &link_id, &task_id, &item_id),
    )
    .await;
    assert_eq!(
        exec.fetch_item("github", &scope, "401")
            .await
            .comments
            .len(),
        1
    );
    let history = fx
        .store
        .list_ticket_actions("proj-a", &task_id, 10)
        .await
        .unwrap();
    let view = project_action_receipt(&history[0]);
    assert_eq!(view.state, ActionReceiptState::Applied);
    assert_eq!(
        view.applied_via,
        Some(ActionAppliedVia::AlreadyAppliedMarker)
    );
    fx.teardown().await;
}

async fn assert_rate_limit_backoff_then_apply(
    fx: &PgFixture,
    exec: &FakeEdgeExecutor,
    worker: &WritebackOutboxWorker<FakeEdgeExecutor>,
    scope: &checklist_integration_core::ExternalScope,
) {
    exec.push_error(EdgeClientError::EdgeRefused {
        status: 429,
        code: "RATE_LIMITED".into(),
        reason_code: Some(IntegrationReasonCode::RateLimited),
        missing_permissions: Vec::new(),
        retry_after_at: Some(OffsetDateTime::now_utc() + Duration::seconds(90)),
        message: "rate limited".into(),
    });
    let first = worker.drain_once().await.unwrap();
    assert_eq!((first.leased, first.retried, first.applied), (1, 1, 0));
    assert_eq!(worker.drain_once().await.unwrap().leased, 0);

    fx.advance_actions_due_now().await;
    let second = worker.drain_once().await.unwrap();
    assert_eq!((second.leased, second.applied), (1, 1));
    assert_eq!(
        exec.fetch_item("github", scope, "401").await.comments.len(),
        1
    );
}

async fn simulate_restore_replay(
    fx: &PgFixture,
    worker: &WritebackOutboxWorker<FakeEdgeExecutor>,
    ids: (&str, &str, &str, &str, &str, &str),
) {
    let (action_id, marker, conn_id, link_id, task_id, item_id) = ids;
    sqlx::query("DELETE FROM checklist.integration_actions WHERE id = $1")
        .bind(action_id)
        .execute(&fx.pool)
        .await
        .unwrap();
    fx.store
        .enqueue_action(&EnqueueActionInput {
            idempotency_marker: marker.to_owned(),
            max_attempts: 5,
            trigger_event: ActionTriggerEvent::Done,
            action_kind: ExternalActionKind::CloseCompleted,
            comment_body: "Fixed retry edge case.".into(),
            commit_sha: Some("0123456".into()),
            project_id: "proj-a".into(),
            task_id: task_id.to_owned(),
            external_item_id: item_id.to_owned(),
            link_id: link_id.to_owned(),
            connection_id: conn_id.to_owned(),
        })
        .await
        .unwrap();
    fx.store.pause_all_links_after_restore().await.unwrap();
    assert_eq!(worker.drain_once().await.unwrap().leased, 0);
    fx.store.resume_paused_links(Some(link_id)).await.unwrap();
    let after_resume = worker.drain_once().await.unwrap();
    assert_eq!((after_resume.leased, after_resume.applied), (1, 1));
}

#[checklist_test_pg::integration_test]
async fn permanent_failures_isolate_account_vs_link_health_and_project_refs() {
    let fx = PgFixture::open().await;
    let (reg, exec, worker) =
        build_test_harness(&fx, "acme/health", &["501", "502"], "acme/s", &[]);
    let (conn_id, link_id) = fx
        .seed_link(
            "github",
            "github.com",
            "acme/health",
            &WriteBackConfig::default(),
        )
        .await;
    let (t_link, _) = fx
        .import_item(
            &link_id,
            "501",
            "acme/health#501",
            "https://github.com/acme/health/issues/501",
        )
        .await;
    let (t_acct, _) = fx
        .import_item(
            &link_id,
            "502",
            "acme/health#502",
            "https://github.com/acme/health/issues/502",
        )
        .await;

    assert_open_ticket_refs(&fx, &reg, &t_link).await;
    verify_link_scope_not_found(&fx, &reg, &exec, &worker, (&conn_id, &link_id, &t_link)).await;
    verify_account_permission_missing(&fx, &reg, &exec, &worker, (&conn_id, &t_acct)).await;
    fx.teardown().await;
}

async fn assert_open_ticket_refs(
    fx: &PgFixture,
    registry: &IntegrationProviderRegistry,
    task_id: &str,
) {
    let mut tx = fx.pool.begin().await.unwrap();
    let cards = load_ticket_external_cards(&mut tx, registry, "proj-a", task_id, true)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_single_open_github_card(&cards);
    let planned = cards[0].item.planned.as_ref().unwrap();
    assert!(!planned.on_done_text.contains("when Done"));
    assert!(!planned.on_cancel_text.contains("when Canceled"));
    assert!(cards[0].item.last_receipt.is_none());
    let json = serde_json::to_value(&cards[0]).unwrap();
    assert_eq!(json["host"], "github.com");
    assert_eq!(json["provider_id"], "github");
}

async fn verify_link_scope_not_found(
    fx: &PgFixture,
    registry: &IntegrationProviderRegistry,
    exec: &FakeEdgeExecutor,
    worker: &WritebackOutboxWorker<FakeEdgeExecutor>,
    ids: (&str, &str, &str),
) {
    let (conn_id, link_id, task_id) = ids;
    enqueue_done_with_note(fx, registry, task_id, None).await;
    exec.push_error(EdgeClientError::EdgeRefused {
        status: 404,
        code: "SCOPE_NOT_FOUND".into(),
        reason_code: Some(IntegrationReasonCode::ScopeNotFound),
        missing_permissions: Vec::new(),
        retry_after_at: None,
        message: "Repository not found.".into(),
    });
    let r1 = worker.drain_once().await.unwrap();
    assert_eq!((r1.leased, r1.failed), (1, 1));
    assert_eq!(
        fx.store.get_link(link_id).await.unwrap().health_state,
        LinkHealthState::NeedsAttention
    );
    assert_eq!(
        fx.store.get_connection(conn_id).await.unwrap().state,
        ConnectionState::Active
    );

    let mut tx = fx.pool.begin().await.unwrap();
    let closed_cards = load_ticket_external_cards(&mut tx, registry, "proj-a", task_id, false)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert!(closed_cards[0].item.planned.is_none());
    let receipt = closed_cards[0].item.last_receipt.as_ref().unwrap();
    assert_eq!(receipt.state, ActionReceiptState::Failed);
    assert_eq!(
        receipt.reason_code,
        Some(IntegrationReasonCode::ScopeNotFound)
    );
}

async fn verify_account_permission_missing(
    fx: &PgFixture,
    registry: &IntegrationProviderRegistry,
    exec: &FakeEdgeExecutor,
    worker: &WritebackOutboxWorker<FakeEdgeExecutor>,
    ids: (&str, &str),
) {
    let (conn_id, task_id) = ids;
    enqueue_done_with_note(fx, registry, task_id, None).await;
    exec.push_error(EdgeClientError::EdgeRefused {
        status: 403,
        code: "INTEGRATION_CREDENTIAL_VALIDATION_FAILED".into(),
        reason_code: Some(IntegrationReasonCode::PermissionMissing),
        missing_permissions: vec!["issues:write".into()],
        retry_after_at: None,
        message: "Token lacks issues:write.".into(),
    });
    let r2 = worker.drain_once().await.unwrap();
    assert_eq!((r2.leased, r2.failed), (1, 1));
    let conn = fx.store.get_connection(conn_id).await.unwrap();
    assert_eq!(conn.state, ConnectionState::NeedsAttention);
    assert_eq!(
        conn.reason_code,
        Some(IntegrationReasonCode::PermissionMissing)
    );
    assert_eq!(conn.missing_permissions, vec!["issues:write".to_owned()]);
    let actions = fx
        .store
        .list_ticket_actions("proj-a", task_id, 5)
        .await
        .unwrap();
    assert_eq!(actions[0].state, ActionOutboxState::Failed);
}

async fn enqueue_done_with_note(
    fx: &PgFixture,
    registry: &IntegrationProviderRegistry,
    task_id: &str,
    note: Option<&str>,
) -> (String, String) {
    let mut tx = fx.pool.begin().await.unwrap();
    let out = enqueue_writeback_for_transition(
        &mut tx,
        registry,
        &WritebackTransitionInput {
            store_incarnation: fx.identity.incarnation,
            project_id: "proj-a",
            task_id,
            transition_revision: 5,
            target: TicketTransitionTarget::Done {
                review_passed: true,
            },
            external_note: note,
            commit_sha: Some("0123456"),
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    (
        out.enqueued[0].id.clone(),
        out.enqueued[0].idempotency_marker.clone(),
    )
}
