//! Integration tests for `collect_integration_diagnostics` against PostgreSQL 19 (`CL-747`).

use std::sync::Arc;

use checklist_integration_core::{
    FakeSourceConfig, IntegrationReasonCode, NormalizedExternalState,
};
use checklist_integration_runner::{
    DiagnosticsInput, HandoffCollector, IntegrationDiagnostics, build_integration_diagnostics,
};
use checklist_store_integrations::{
    CheckRunScopeKind, CheckRunState, IntegrationStore, LinkHealthState, LinkState,
};
use time::OffsetDateTime;

use crate::support::{
    TestHarness,
    sources::{build_registry, mock_item, mock_scope, valid_token_behavior},
};

fn diag_source_config(t0: OffsetDateTime) -> FakeSourceConfig {
    let mut cfg = FakeSourceConfig::default();
    cfg.credentials
        .insert("tok_diag_ok".into(), valid_token_behavior("diag-bot"));
    cfg.scopes.push(mock_scope("acme/diag-ok"));
    cfg.items.insert(
        "acme/diag-ok".into(),
        vec![mock_item(
            "acme/diag-ok",
            "77",
            NormalizedExternalState::Open,
            t0,
        )],
    );
    cfg
}

#[checklist_test_pg::integration_test]
async fn collect_integration_diagnostics_reports_runs_schedule_and_per_link_status() {
    let t0 = OffsetDateTime::now_utc();
    let fx = TestHarness::start(build_registry(diag_source_config(t0))).await;
    let conn_id = fx
        .create_encrypted_connection("tok_diag_ok", "diag-bot")
        .await;
    let revocable_conn = fx
        .create_encrypted_connection("tok_diag_ok", "revocable-bot")
        .await;
    let ok_link = fx
        .create_link(&conn_id, "proj-alpha", "acme/diag-ok", 25)
        .await;
    let missing_link = fx
        .create_link(&conn_id, "proj-beta", "acme/diag-missing", 25)
        .await;
    let no_acct_link = fx
        .create_link(&revocable_conn, "proj-beta", "acme/diag-revoked", 25)
        .await;
    let rev_rec = fx.store.get_connection(&revocable_conn).await.unwrap();
    fx.store
        .revoke_connection(&revocable_conn, rev_rec.revision)
        .await
        .expect("revoke connection so link becomes no_account");

    let accepted = fx.admit_owner_global_check().await;
    let runner = fx.open_runner(Arc::new(HandoffCollector::new()));
    let finished = runner.execute_run(&accepted.run_id).await.expect("run");
    assert_eq!(finished.state, CheckRunState::Succeeded);

    assert_global_and_paused_diagnostics(
        &fx,
        &finished.id,
        (&ok_link, &missing_link, &no_acct_link),
    )
    .await;
    fx.teardown().await;
}

async fn collect_diagnostics_via_store(
    store: &IntegrationStore,
    project_id: Option<&str>,
) -> IntegrationDiagnostics {
    let settings = store.get_installation_settings().await.unwrap();
    let connections = store.list_connections(None, None, 200).await.unwrap();
    let (links, scope_kind) = match project_id {
        Some(pid) => (
            store.list_links_for_project(pid).await.unwrap(),
            CheckRunScopeKind::Project,
        ),
        None => (
            store.list_all_non_removed_links().await.unwrap(),
            CheckRunScopeKind::Global,
        ),
    };
    let (last_run, active_run) = match store
        .latest_check_run(scope_kind, project_id)
        .await
        .unwrap()
    {
        Some(run) if !matches!(run.state, CheckRunState::Succeeded | CheckRunState::Failed) => (
            store
                .latest_finished_check_run(scope_kind, project_id)
                .await
                .unwrap(),
            Some(run),
        ),
        other => (other, None),
    };
    let input = DiagnosticsInput {
        settings,
        last_run,
        active_run,
        links,
        connections,
    };
    build_integration_diagnostics(&input, OffsetDateTime::now_utc())
}

async fn assert_global_and_paused_diagnostics(
    fx: &TestHarness,
    run_id: &str,
    (ok_link, missing_link, no_acct_link): (&str, &str, &str),
) {
    let global_diag = collect_diagnostics_via_store(&fx.store, None).await;
    let last_run = global_diag.last_run.as_ref().expect("last_run present");
    assert_eq!(
        (
            global_diag.interval_hours,
            global_diag.settings_revision,
            global_diag.active_run.is_none(),
            global_diag.next_automatic_run_at.is_some(),
            global_diag.paused_restore_count,
            last_run.run_id.as_str(),
            last_run.counts.new,
            last_run.counts.failed,
        ),
        (Some(48.0), 1, true, true, 0, run_id, 1, 1)
    );
    assert_eq!(global_diag.links.len(), 3);
    let ok_entry = global_diag
        .links
        .iter()
        .find(|l| l.link_id == ok_link)
        .unwrap();
    assert_eq!(ok_entry.health_state, LinkHealthState::Healthy);
    let missing_entry = global_diag
        .links
        .iter()
        .find(|l| l.link_id == missing_link)
        .unwrap();
    assert_eq!(
        (missing_entry.health_state, missing_entry.reason_code),
        (
            LinkHealthState::NeedsAttention,
            Some(IntegrationReasonCode::ScopeNotFound),
        )
    );
    let no_acct_entry = global_diag
        .links
        .iter()
        .find(|l| l.link_id == no_acct_link)
        .unwrap();
    assert_eq!(no_acct_entry.state, LinkState::NoAccount);
    let json = serde_json::to_string(&global_diag).expect("serialize");
    assert!(!json.contains("tok_diag_ok") && !json.contains("https://"));
    assert_paused_global_and_project_diagnostics(fx, run_id).await;
}

async fn assert_paused_global_and_project_diagnostics(fx: &TestHarness, finished_run_id: &str) {
    fx.store
        .pause_all_links_after_restore()
        .await
        .expect("pause links");
    let queued = fx.admit_owner_global_check().await;
    let global_paused = collect_diagnostics_via_store(&fx.store, None).await;
    assert_eq!(global_paused.paused_restore_count, 2);
    assert_eq!(global_paused.links.len(), 3);
    assert!(
        global_paused
            .links
            .iter()
            .any(|l| l.state == LinkState::NoAccount)
    );
    assert_eq!(
        global_paused.active_run.as_ref().map(|r| r.run_id.as_str()),
        Some(queued.run_id.as_str())
    );
    assert_eq!(
        global_paused.last_run.as_ref().map(|r| r.run_id.as_str()),
        Some(finished_run_id)
    );
    let proj_diag = collect_diagnostics_via_store(&fx.store, Some("proj-alpha")).await;
    assert_eq!(
        (
            proj_diag.paused_restore_count,
            proj_diag.links.len(),
            proj_diag.links[0].state,
            proj_diag.links[0].reason_code,
        ),
        (
            1,
            1,
            LinkState::PausedRestore,
            Some(IntegrationReasonCode::PausedAfterRestore),
        )
    );
}
