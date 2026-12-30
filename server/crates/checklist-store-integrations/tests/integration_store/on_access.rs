//! Disposable PostgreSQL 19 tests for `next_due_action_at` and pending dirty invalidation (`CL-1030`).

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use checklist_integration_core::{
    ActionAppliedVia, ActionReceiptState, ExternalActionKind, ExternalActionReceipt,
    IntegrationReasonCode,
};
use checklist_store_integrations::{
    CheckRunScopeKind, CheckRunTrigger, ConnectionState, StartCheckRunInput,
    register_pending_work_flag,
};
use time::OffsetDateTime;
use uuid::Uuid;

use super::fixture::PgFixture;

#[checklist_test_pg::integration_test]
async fn next_due_action_at_tracks_earliest_active_pending_or_leased_action() {
    let fx = PgFixture::open().await;
    let (conn_id, link_id) = fx.seed_github_link("acme/due-repo").await;
    let (task_id, item_id) = fx.import_created(&link_id, "601").await;
    assert!(fx.store.next_due_action_at().await.unwrap().is_none());

    let pending = fx
        .enqueue_done_action(
            (&conn_id, &link_id),
            (&task_id, &item_id),
            ExternalActionKind::CloseCompleted,
            "m-due-1",
        )
        .await;
    assert_eq!(
        fx.store.next_due_action_at().await.unwrap(),
        Some(pending.due_at)
    );

    let leased = fx
        .store
        .lease_due_actions("worker-due", 120, 5)
        .await
        .unwrap();
    assert_eq!(leased.len(), 1);
    assert_eq!(
        fx.store.next_due_action_at().await.unwrap(),
        leased[0].lease_expires_at
    );

    fx.store.pause_all_links_after_restore().await.unwrap();
    assert!(fx.store.next_due_action_at().await.unwrap().is_none());

    fx.store.resume_paused_links(Some(&link_id)).await.unwrap();
    assert_eq!(
        fx.store.next_due_action_at().await.unwrap(),
        leased[0].lease_expires_at
    );

    let receipt = ExternalActionReceipt {
        state: ActionReceiptState::Applied,
        applied_via: Some(ActionAppliedVia::Executed),
        text: "Done".into(),
        at: OffsetDateTime::now_utc(),
        external_action_id: None,
        reason_code: None,
    };
    fx.store
        .record_action_receipt(&pending.id, "worker-due", &receipt)
        .await
        .unwrap();
    assert!(fx.store.next_due_action_at().await.unwrap().is_none());
    fx.teardown().await;
}

#[checklist_test_pg::integration_test]
async fn store_mutations_mark_pending_work_for_matching_identity_only() {
    let fx = PgFixture::open().await;
    let flag = Arc::new(AtomicBool::new(false));
    let other_flag = Arc::new(AtomicBool::new(false));
    let other_id = checklist_store_core::Identity {
        server_id: Uuid::new_v4(),
        incarnation: Uuid::new_v4(),
    };
    let _reg = register_pending_work_flag(fx.identity, Arc::clone(&flag));
    let _other = register_pending_work_flag(other_id, Arc::clone(&other_flag));

    let (conn_id, _link_id) = fx.seed_github_link("acme/dirty-repo").await;
    assert!(flag.swap(false, Ordering::SeqCst));
    assert!(!other_flag.load(Ordering::SeqCst));

    let settings = fx.store.get_installation_settings().await.unwrap();
    fx.store
        .save_installation_settings(Some(24.0), settings.settings_revision)
        .await
        .unwrap();
    assert!(flag.swap(false, Ordering::SeqCst));

    assert_health_and_run_invalidation(&fx, &conn_id, &flag).await;
    assert!(!other_flag.load(Ordering::SeqCst));
    fx.teardown().await;
}

async fn assert_health_and_run_invalidation(fx: &PgFixture, conn_id: &str, flag: &AtomicBool) {
    fx.store
        .set_connection_health(
            conn_id,
            ConnectionState::NeedsAttention,
            Some(IntegrationReasonCode::CredentialRejected),
            &[],
        )
        .await
        .unwrap();
    assert!(
        !flag.load(Ordering::SeqCst),
        "failure health transition must not self-retrigger"
    );

    fx.store
        .set_connection_health(conn_id, ConnectionState::Active, None, &[])
        .await
        .unwrap();
    assert!(flag.swap(false, Ordering::SeqCst));

    let _ = fx
        .store
        .start_or_join_check_run(&StartCheckRunInput {
            scope_kind: CheckRunScopeKind::Global,
            project_id: None,
            trigger: CheckRunTrigger::Schedule,
            triggered_by: "service:integration-check".into(),
            observer_operation_id: None,
        })
        .await
        .unwrap();
    assert!(
        !flag.load(Ordering::SeqCst),
        "scheduled check enqueue must not self-retrigger"
    );

    let _ = fx
        .store
        .start_or_join_check_run(&StartCheckRunInput {
            scope_kind: CheckRunScopeKind::Project,
            project_id: Some("proj-a".into()),
            trigger: CheckRunTrigger::Agent,
            triggered_by: "agent:test".into(),
            observer_operation_id: None,
        })
        .await
        .unwrap();
    assert!(flag.swap(false, Ordering::SeqCst));
}
