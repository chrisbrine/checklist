//! Disposable PostgreSQL 19 tests for check runs, observer scope isolation,
//! installation schedule settings, and post-restore / new-incarnation link pause (`CL-744`).

use checklist_integration_core::{
    ExternalActionKind, IntegrationReasonCode, IntegrationRefusalCode,
};
use checklist_store_integrations::{
    CheckRunCounts, CheckRunLinkResult, CheckRunScopeKind, CheckRunState, CheckRunTrigger,
    CheckRunWaitReason, LinkState, StartCheckRunInput, pause_all_links_after_restore,
};
use serde_json::Value;
use sqlx::AssertSqlSafe;
use uuid::Uuid;

use super::fixture::{PgFixture, sample_intake_input};

#[checklist_test_pg::integration_test]
async fn check_run_join_observer_scope_isolation_and_interval_settings() {
    let fx = PgFixture::open().await;
    assert_installation_interval_settings(&fx).await;

    let global_op = fx.seed_operation(None, "integration_check_now").await;
    let project_op = fx
        .seed_operation(Some("proj-a"), "integration_check_now")
        .await;

    let started = fx
        .store
        .start_or_join_check_run(&StartCheckRunInput {
            scope_kind: CheckRunScopeKind::Global,
            project_id: None,
            trigger: CheckRunTrigger::Owner,
            triggered_by: "owner:chris".into(),
            observer_operation_id: Some(global_op),
        })
        .await
        .unwrap();
    assert!(!started.joined);

    let joined = fx
        .store
        .start_or_join_check_run(&StartCheckRunInput {
            scope_kind: CheckRunScopeKind::Project,
            project_id: Some("proj-a".into()),
            trigger: CheckRunTrigger::Agent,
            triggered_by: "agent:sess-1".into(),
            observer_operation_id: Some(project_op),
        })
        .await
        .unwrap();
    assert!(joined.joined);
    assert_eq!(joined.run.id, started.run.id);
    assert_eq!(
        fx.store
            .list_run_observers(&started.run.id)
            .await
            .unwrap()
            .len(),
        2
    );

    let waiting = fx
        .store
        .mark_check_run_waiting(&started.run.id, CheckRunWaitReason::BackupCapture)
        .await
        .unwrap();
    assert_eq!(waiting.state, CheckRunState::Waiting);
    let running = fx
        .store
        .mark_check_run_running(&started.run.id, 2)
        .await
        .unwrap();
    assert_eq!(running.state, CheckRunState::Running);

    assert_run_completion_and_project_projection(&fx, &started.run.id, project_op).await;
    fx.teardown().await;
}

fn sample_multi_project_run_results() -> (CheckRunCounts, Vec<CheckRunLinkResult>) {
    let results = vec![
        CheckRunLinkResult {
            link_id: "link-a".into(),
            project_id: "proj-a".into(),
            provider_id: "github".into(),
            external_scope: "acme/alpha".into(),
            new: 2,
            skipped: 1,
            carried_over: 0,
            failed: 0,
            error_code: None,
        },
        CheckRunLinkResult {
            link_id: "link-b".into(),
            project_id: "proj-b".into(),
            provider_id: "github".into(),
            external_scope: "acme/secret-beta".into(),
            new: 5,
            skipped: 0,
            carried_over: 1,
            failed: 0,
            error_code: None,
        },
    ];
    let counts = CheckRunCounts {
        new: 7,
        skipped: 1,
        carried_over: 1,
        failed: 0,
    };
    (counts, results)
}

async fn assert_run_completion_and_project_projection(
    fx: &PgFixture,
    run_id: &str,
    project_op: Uuid,
) {
    let (counts, results) = sample_multi_project_run_results();
    fx.store
        .update_check_run_progress(run_id, 1, Some("acme/alpha"), counts, &results[..1])
        .await
        .unwrap();
    let (finished, settled) = fx
        .store
        .finish_check_run(run_id, true, counts, &results)
        .await
        .unwrap();
    assert_eq!(
        (
            finished.state,
            settled,
            fx.store.get_check_run(run_id).await.unwrap().id,
            fx.store
                .latest_check_run(CheckRunScopeKind::Global, None)
                .await
                .unwrap()
                .is_some(),
        ),
        (CheckRunState::Succeeded, 2, run_id.to_owned(), true)
    );

    let proj_result: Value = sqlx::query_scalar(
        "SELECT c.result FROM checklist.operations op
         JOIN checklist.commands c ON (c.principal, c.command_id) = (op.principal, op.command_id)
         WHERE op.id = $1",
    )
    .bind(project_op)
    .fetch_one(&fx.pool)
    .await
    .unwrap();
    assert_eq!(
        (
            proj_result["counts"]["new"].as_i64(),
            proj_result["per_link_results"].as_array().unwrap().len(),
            serde_json::to_string(&proj_result)
                .unwrap()
                .contains("secret-beta"),
        ),
        (Some(2), 1, false)
    );
}

async fn assert_installation_interval_settings(fx: &PgFixture) {
    let initial = fx.store.get_installation_settings().await.unwrap();
    assert_eq!(initial.check_interval_hours, Some(48.0));
    assert_eq!(initial.settings_revision, 1);

    assert_bad_intervals_rejected(fx).await;
    let saved = fx
        .store
        .save_installation_settings(Some(720.0), 1)
        .await
        .unwrap();
    assert_eq!(saved.check_interval_hours, Some(720.0));
    assert_eq!(saved.settings_revision, 2);
    let disabled = fx.store.save_installation_settings(None, 2).await.unwrap();
    assert_eq!(disabled.check_interval_hours, None);
    assert_eq!(disabled.settings_revision, 3);
    assert_fractional_round_trips(fx).await;
}

async fn assert_fractional_round_trips(fx: &PgFixture) {
    for hours in [0.1, 0.125, 1.5, 23.99] {
        let revision = fx
            .store
            .get_installation_settings()
            .await
            .unwrap()
            .settings_revision;
        fx.store
            .save_installation_settings(Some(hours), revision)
            .await
            .unwrap();
        let actual = fx.store.get_installation_settings().await.unwrap();
        assert_eq!(actual.check_interval_hours, Some(hours));
    }
}

#[checklist_test_pg::integration_test]
async fn restore_and_new_incarnation_pause_links_and_block_outbox_until_confirmed() {
    let fx = PgFixture::open().await;
    let link_id = seed_active_link_with_pending_action(&fx).await;
    let op_id = fx.seed_operation(None, "integration_check_now").await;
    let run = fx
        .store
        .start_or_join_check_run(&StartCheckRunInput {
            scope_kind: CheckRunScopeKind::Global,
            project_id: None,
            trigger: CheckRunTrigger::Schedule,
            triggered_by: "schedule".into(),
            observer_operation_id: Some(op_id),
        })
        .await
        .unwrap()
        .run;
    fx.store.mark_check_run_running(&run.id, 1).await.unwrap();

    let pause = fx.store.pause_all_links_after_restore().await.unwrap();
    assert_eq!(
        (
            pause.paused_links,
            pause.failed_runs,
            pause.failed_observers
        ),
        (1, 1, 1)
    );
    assert_paused_blocks_work_and_resumes(&fx, &link_id, op_id).await;
    assert_incarnation_switch_and_restore_sql(&fx, &link_id).await;
    fx.teardown().await;
}

async fn seed_active_link_with_pending_action(fx: &PgFixture) -> String {
    let (conn_id, link_id) = fx.seed_github_link("acme/restore-repo").await;
    let (task_id, item_id) = fx.import_created(&link_id, "88").await;
    fx.enqueue_done_action(
        (&conn_id, &link_id),
        (&task_id, &item_id),
        ExternalActionKind::Comment,
        "restore-hold-marker",
    )
    .await;
    link_id
}

async fn assert_incarnation_switch_and_restore_sql(fx: &PgFixture, link_id: &str) {
    let same = fx.store.reconcile_incarnation().await.unwrap();
    assert_eq!(
        (
            same.incarnation_changed,
            fx.store.get_link(link_id).await.unwrap().state
        ),
        (false, LinkState::Active)
    );

    let next_incarnation = Uuid::new_v4();
    sqlx::query("UPDATE checklist.installation SET incarnation = $1 WHERE singleton")
        .bind(next_incarnation)
        .execute(&fx.pool)
        .await
        .unwrap();
    let new_primary = checklist_store_core::Primary::for_verified_primary(
        fx.pool.clone(),
        checklist_store_core::Identity {
            server_id: fx.identity.server_id,
            incarnation: next_incarnation,
        },
    );
    let new_store = checklist_store_integrations::IntegrationStore::from_primary(&new_primary);
    let switched = new_store.reconcile_incarnation().await.unwrap();
    assert_eq!(
        (
            switched.incarnation_changed,
            switched.pause.paused_links,
            new_store.get_link(link_id).await.unwrap().state,
        ),
        (true, 1, LinkState::PausedRestore)
    );

    assert_restore_sql_pauses_links(fx, &new_store, link_id).await;
    new_store.pool().close().await;
}

async fn assert_restore_sql_pauses_links(
    fx: &PgFixture,
    store: &checklist_store_integrations::IntegrationStore,
    link_id: &str,
) {
    store.resume_paused_links(None).await.unwrap();
    let mut tx = fx.pool.begin().await.unwrap();
    sqlx::raw_sql(AssertSqlSafe(include_str!(
        "../../../checklist-store-backup-records/src/restore.sql"
    )))
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::raw_sql(AssertSqlSafe(include_str!(
        "../../../checklist-store-backup-records/src/restore_integrations.sql"
    )))
    .execute(&mut *tx)
    .await
    .unwrap();
    let second_pause = pause_all_links_after_restore(&mut tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        (
            second_pause.paused_links,
            store.get_link(link_id).await.unwrap().state
        ),
        (0, LinkState::PausedRestore)
    );
}

async fn assert_paused_blocks_work_and_resumes(fx: &PgFixture, link_id: &str, op_id: Uuid) {
    let paused = fx.store.get_link(link_id).await.unwrap();
    let op_state: (String, Option<String>) =
        sqlx::query_as("SELECT state, interruption_code FROM checklist.operations WHERE id = $1")
            .bind(op_id)
            .fetch_one(&fx.pool)
            .await
            .unwrap();
    assert_eq!(
        (paused.state, paused.last_error_code, op_state),
        (
            LinkState::PausedRestore,
            Some(IntegrationReasonCode::PausedAfterRestore),
            ("failed".into(), Some("OPERATION_RESTORED".into())),
        )
    );

    let leased_while_paused = fx
        .store
        .lease_due_actions("w-paused", 60, 10)
        .await
        .unwrap()
        .len();
    let intake_err = fx
        .store
        .import_item_atomic(&sample_intake_input(link_id, fx.identity.incarnation, "89"))
        .await
        .unwrap_err();
    assert_eq!(
        (leased_while_paused, intake_err.code()),
        (
            0,
            IntegrationRefusalCode::IntegrationLinkPausedRestore.as_str()
        )
    );

    let resumed = fx.store.resume_paused_links(Some(link_id)).await.unwrap();
    let leased_after = fx
        .store
        .lease_due_actions("w-resumed", 60, 10)
        .await
        .unwrap()
        .len();
    assert_eq!(
        (
            resumed.len(),
            resumed[0].state,
            resumed[0].last_error_code,
            leased_after
        ),
        (1, LinkState::Active, None, 1)
    );
}

async fn assert_bad_intervals_rejected(fx: &PgFixture) {
    for invalid in [
        Some(-1.0),
        Some(0.0),
        Some(0.099),
        Some(720.1),
        Some(f64::NAN),
    ] {
        let err = fx
            .store
            .save_installation_settings(invalid, 1)
            .await
            .unwrap_err();
        assert_eq!(
            err.code(),
            IntegrationRefusalCode::IntegrationCheckIntervalInvalid.as_str()
        );
    }
    let stale = fx
        .store
        .save_installation_settings(Some(24.0), 9)
        .await
        .unwrap_err();
    assert_eq!(stale.code(), "REVISION_CONFLICT");
}
