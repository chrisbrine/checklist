//! CL-997 store regression tests: >200 connections without silent truncation,
//! idempotent observer attachment, and `remove_link` canceling leased actions.

use checklist_integration_core::{ExternalActionKind, IntegrationReasonCode};
use checklist_store_integrations::{
    ActionOutboxState, CheckRunScopeKind, CheckRunTrigger, ConnectionState, StartCheckRunInput,
};

use super::fixture::{PgFixture, sample_connection_input, sample_link_input};

#[checklist_test_pg::integration_test]
async fn over_200_connections_and_remove_leased_and_observer_idempotent() {
    let fx = PgFixture::open().await;
    let (active_conn_id, link_id, link_rev) = assert_over_200_connections(&fx).await;
    assert_remove_link_cancels_leased(&fx, &active_conn_id, &link_id, link_rev).await;
    assert_observer_replay_idempotent(&fx).await;
    fx.teardown().await;
}

async fn assert_over_200_connections(fx: &PgFixture) -> (String, String, i64) {
    for idx in 0..204 {
        let mut inp = sample_connection_input("github", "github.com");
        inp.account_display = format!("bot-{idx:03}");
        inp.initial_state = ConnectionState::NeedsAttention;
        inp.reason_code = Some(IntegrationReasonCode::CredentialExpired);
        fx.store.create_connection(&inp).await.unwrap();
    }
    let active_conn = fx
        .store
        .create_connection(&sample_connection_input("github", "github.com"))
        .await
        .unwrap();
    let link = fx
        .store
        .create_link(&sample_link_input(
            &active_conn.id,
            "proj-a",
            "acme/conn-205",
            None,
        ))
        .await
        .unwrap();
    assert!(fx.store.has_eligible_active_link().await.unwrap());
    assert_eq!(
        fx.store
            .list_all_connections(None, None)
            .await
            .unwrap()
            .len(),
        205
    );
    let exact = fx
        .store
        .get_connections_by_ids(std::slice::from_ref(&active_conn.id))
        .await
        .unwrap();
    assert_eq!(exact.len(), 1);
    assert_eq!(exact[0].id, active_conn.id);
    (active_conn.id, link.id, link.revision)
}

async fn assert_remove_link_cancels_leased(
    fx: &PgFixture,
    conn_id: &str,
    link_id: &str,
    link_rev: i64,
) {
    let (task_id, item_id) = fx.import_created(link_id, "205").await;
    fx.enqueue_done_action(
        (conn_id, link_id),
        (&task_id, &item_id),
        ExternalActionKind::Comment,
        "cl997-remove-leased",
    )
    .await;
    let leased = fx
        .store
        .lease_due_actions("link-rem-w", 60, 5)
        .await
        .unwrap();
    assert_eq!(leased.len(), 1);
    let removed = fx.store.remove_link(link_id, link_rev).await.unwrap();
    assert_eq!(removed.actions_canceled, 1);
    let actions = fx
        .store
        .list_ticket_actions("proj-a", &task_id, 5)
        .await
        .unwrap();
    assert_eq!(actions[0].state, ActionOutboxState::CanceledDisconnect);
}

async fn assert_observer_replay_idempotent(fx: &PgFixture) {
    let op_id = fx
        .seed_operation(Some("proj-a"), "integration_check_start")
        .await;
    let req = StartCheckRunInput {
        scope_kind: CheckRunScopeKind::Project,
        project_id: Some("proj-a".into()),
        trigger: CheckRunTrigger::Agent,
        triggered_by: "agent:idemp".into(),
        observer_operation_id: Some(op_id),
    };
    let first = fx.store.start_or_join_check_run(&req).await.unwrap();
    let replay = fx.store.start_or_join_check_run(&req).await.unwrap();
    assert_eq!(
        (first.run.id.as_str(), first.joined),
        (replay.run.id.as_str(), replay.joined)
    );
    let obs = fx
        .store
        .get_observer_by_operation(op_id)
        .await
        .unwrap()
        .expect("observer lookup by operation_id");
    assert_eq!(obs.run_id, first.run.id);
}
