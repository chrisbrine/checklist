//! CL-997 write-back regression tests: expired-lease `max_attempts` cap, mid-batch
//! lease expiry preventing duplicate external delivery, per-action batch error isolation,
//! leased action cancellation on revoke/remove, and `record_action_retry` disconnect guard.

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use checklist_integration_core::{
    ActionAppliedVia, ActionReceiptState, ExternalActionKind, ExternalActionReceipt,
    IntegrationReasonCode,
};
use checklist_integration_edge::EdgeClientError;
use checklist_integration_writeback::{
    EdgeActionExecutor, EdgeActionRequest, ExecutorFuture, WriteBackConfig, WritebackOutboxWorker,
    WritebackWorkerConfig,
};
use checklist_store_integrations::{ActionOutboxState, ActionTriggerEvent, EnqueueActionInput};
use sqlx::PgPool;
use time::OffsetDateTime;

use super::fake_edge::build_test_harness;
use super::fixture::PgFixture;

struct HookedExecutor {
    pool: PgPool,
    sql_on_first: &'static str,
    target_action_id: String,
    calls: AtomicUsize,
}

impl HookedExecutor {
    async fn run_call(&self) -> Result<ExternalActionReceipt, EdgeClientError> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        if n == 0 {
            sqlx::query(self.sql_on_first)
                .bind(&self.target_action_id)
                .execute(&self.pool)
                .await
                .unwrap();
        }
        Ok(ExternalActionReceipt {
            state: ActionReceiptState::Applied,
            applied_via: Some(ActionAppliedVia::Executed),
            text: "Applied".into(),
            at: OffsetDateTime::now_utc(),
            external_action_id: Some(format!("ext-{n}")),
            reason_code: None,
        })
    }
}

impl EdgeActionExecutor for HookedExecutor {
    fn apply_action<'a>(
        &'a self,
        _request: EdgeActionRequest,
    ) -> ExecutorFuture<'a, Result<ExternalActionReceipt, EdgeClientError>> {
        Box::pin(self.run_call())
    }
}

async fn enqueue_action(
    fx: &PgFixture,
    ids: (&str, &str, &str, &str),
    marker: &str,
    max_attempts: i32,
) -> String {
    let (conn_id, link_id, task_id, item_id) = ids;
    fx.store
        .enqueue_action(&EnqueueActionInput {
            idempotency_marker: marker.into(),
            max_attempts,
            trigger_event: ActionTriggerEvent::Done,
            action_kind: ExternalActionKind::Comment,
            comment_body: "Resolved cleanly in Checklist.".into(),
            commit_sha: None,
            project_id: "proj-a".into(),
            task_id: task_id.into(),
            external_item_id: item_id.into(),
            link_id: link_id.into(),
            connection_id: conn_id.into(),
        })
        .await
        .unwrap()
        .id
}

#[checklist_test_pg::integration_test]
async fn expired_lease_fails_exhausted_rows_and_mid_batch_expiry_skips_duplicate_delivery() {
    let fx = PgFixture::open().await;
    let (reg, _, _) = build_test_harness(&fx, "acme/race", &["1", "2", "3"], "acme/s", &[]);
    let (conn_id, link_id) = fx
        .seed_link(
            "github",
            "github.com",
            "acme/race",
            &WriteBackConfig::default(),
        )
        .await;
    let (t1, i1) = fx
        .import_item(
            &link_id,
            "1",
            "acme/race#1",
            "https://github.com/acme/race/issues/1",
        )
        .await;
    let (t2, i2) = fx
        .import_item(
            &link_id,
            "2",
            "acme/race#2",
            "https://github.com/acme/race/issues/2",
        )
        .await;
    let (t3, i3) = fx
        .import_item(
            &link_id,
            "3",
            "acme/race#3",
            "https://github.com/acme/race/issues/3",
        )
        .await;

    assert_exhausted_expired_lease_fails(&fx, (&conn_id, &link_id, &t1, &i1)).await;
    assert_mid_batch_expiry_avoids_duplicate(
        &fx,
        reg,
        (&conn_id, &link_id),
        ((&t2, &i2), (&t3, &i3)),
    )
    .await;
    fx.teardown().await;
}

async fn assert_exhausted_expired_lease_fails(fx: &PgFixture, ids: (&str, &str, &str, &str)) {
    let exhausted_id = enqueue_action(fx, ids, "m-exhaust", 1).await;
    let leased = fx
        .store
        .lease_due_actions("crashed-worker", 60, 10)
        .await
        .unwrap();
    assert_eq!(leased.len(), 1);
    sqlx::query(
        "UPDATE checklist.integration_actions
         SET lease_expires_at = clock_timestamp() - interval '5 seconds'
         WHERE id = $1",
    )
    .bind(&exhausted_id)
    .execute(&fx.pool)
    .await
    .unwrap();
    assert!(
        fx.store
            .lease_due_actions("next-worker", 60, 10)
            .await
            .unwrap()
            .is_empty()
    );
    let history = fx
        .store
        .list_ticket_actions("proj-a", ids.2, 5)
        .await
        .unwrap();
    assert_eq!(
        (history[0].state, history[0].attempts),
        (ActionOutboxState::Failed, 1)
    );
}

async fn assert_mid_batch_expiry_avoids_duplicate(
    fx: &PgFixture,
    reg: Arc<checklist_integration_core::IntegrationProviderRegistry>,
    scope: (&str, &str),
    items: ((&str, &str), (&str, &str)),
) {
    let _a1 = enqueue_action(fx, (scope.0, scope.1, items.0.0, items.0.1), "m-mid-1", 3).await;
    let a2 = enqueue_action(fx, (scope.0, scope.1, items.1.0, items.1.1), "m-mid-2", 3).await;
    let exec = Arc::new(HookedExecutor {
        pool: fx.pool.clone(),
        sql_on_first: "UPDATE checklist.integration_actions
                       SET lease_expires_at = clock_timestamp() - interval '5 seconds'
                       WHERE id = $1",
        target_action_id: a2,
        calls: AtomicUsize::new(0),
    });
    let worker = WritebackOutboxWorker::new(
        fx.store.clone(),
        reg,
        Arc::clone(&exec),
        WritebackWorkerConfig::new("mid-batch-worker"),
    );
    let summary = worker.drain_once().await.unwrap();
    assert_eq!((summary.leased, summary.applied, summary.errors), (2, 1, 1));
    assert_eq!(exec.calls.load(Ordering::SeqCst), 1);
}

#[checklist_test_pg::integration_test]
async fn batch_error_isolation_and_disconnect_cancels_leased_and_blocks_retry() {
    let fx = PgFixture::open().await;
    let (reg, _, _) = build_test_harness(&fx, "acme/iso", &["10", "11", "12"], "acme/s", &[]);
    let (conn_id, link_id) = fx
        .seed_link(
            "github",
            "github.com",
            "acme/iso",
            &WriteBackConfig::default(),
        )
        .await;
    let (t1, i1) = fx
        .import_item(
            &link_id,
            "10",
            "acme/iso#10",
            "https://github.com/acme/iso/issues/10",
        )
        .await;
    let (t2, i2) = fx
        .import_item(
            &link_id,
            "11",
            "acme/iso#11",
            "https://github.com/acme/iso/issues/11",
        )
        .await;
    let (t3, i3) = fx
        .import_item(
            &link_id,
            "12",
            "acme/iso#12",
            "https://github.com/acme/iso/issues/12",
        )
        .await;

    assert_single_action_error_isolated(&fx, reg, (&conn_id, &link_id), ((&t1, &i1), (&t2, &i2)))
        .await;
    assert_retry_guard_and_revoke_leased(&fx, (&conn_id, &link_id, &t3, &i3)).await;
    fx.teardown().await;
}

async fn assert_single_action_error_isolated(
    fx: &PgFixture,
    reg: Arc<checklist_integration_core::IntegrationProviderRegistry>,
    scope: (&str, &str),
    items: ((&str, &str), (&str, &str)),
) {
    let a1 = enqueue_action(fx, (scope.0, scope.1, items.0.0, items.0.1), "m-iso-1", 3).await;
    let _a2 = enqueue_action(fx, (scope.0, scope.1, items.1.0, items.1.1), "m-iso-2", 3).await;
    let exec = Arc::new(HookedExecutor {
        pool: fx.pool.clone(),
        sql_on_first: "UPDATE checklist.integration_actions SET lease_owner = 'other-worker' WHERE id = $1",
        target_action_id: a1,
        calls: AtomicUsize::new(0),
    });
    let worker = WritebackOutboxWorker::new(
        fx.store.clone(),
        reg,
        Arc::clone(&exec),
        WritebackWorkerConfig::new("iso-worker"),
    );
    let summary = worker.drain_once().await.unwrap();
    assert_eq!((summary.leased, summary.applied, summary.errors), (2, 1, 1));
    let h2 = fx
        .store
        .list_ticket_actions("proj-a", items.1.0, 5)
        .await
        .unwrap();
    assert_eq!(h2[0].state, ActionOutboxState::Applied);
}

async fn assert_retry_guard_and_revoke_leased(fx: &PgFixture, ids: (&str, &str, &str, &str)) {
    let (conn_id, link_id, _, _) = ids;
    let a3 = enqueue_action(fx, ids, "m-disc-retry", 5).await;
    assert_eq!(
        fx.store
            .lease_due_actions("retry-guard-w", 60, 5)
            .await
            .unwrap()
            .len(),
        1
    );
    sqlx::query("UPDATE checklist.integration_links SET state = 'no_account' WHERE id = $1")
        .bind(link_id)
        .execute(&fx.pool)
        .await
        .unwrap();
    let retried = fx
        .store
        .record_action_retry(
            &a3,
            "retry-guard-w",
            IntegrationReasonCode::ProviderUnreachable,
            Some(30),
        )
        .await
        .unwrap();
    assert_eq!(retried.state, ActionOutboxState::CanceledDisconnect);

    sqlx::query("UPDATE checklist.integration_links SET state = 'active' WHERE id = $1")
        .bind(link_id)
        .execute(&fx.pool)
        .await
        .unwrap();
    let _a4 = enqueue_action(fx, ids, "m-revoke-leased", 5).await;
    assert_eq!(
        fx.store
            .lease_due_actions("rev-w", 60, 5)
            .await
            .unwrap()
            .len(),
        1
    );
    let conn = fx.store.get_connection(conn_id).await.unwrap();
    let outcome = fx
        .store
        .revoke_connection(conn_id, conn.revision)
        .await
        .unwrap();
    assert_eq!(outcome.actions_canceled, 2);
}
