//! Offline unit tests for schedule evaluation, failure classification, and
//! diagnostics projection (`CL-747`). Runs without PostgreSQL.

use checklist_integration_core::{
    CredentialKind, ExternalVisibility, IntegrationReasonCode, LinkCursorState, LinkFilterConfig,
    SetupMethodKind, StartMode,
};
use checklist_integration_edge::EdgeClientError;
use checklist_integration_runner::{
    DiagnosticsInput, FAILED_AUTO_CHECK_RETRY_SECONDS, ScheduleEvaluation, ScheduleSkipReason,
    WriteAdmissionStatus, build_integration_diagnostics, classify_edge_error,
    compute_next_automatic_run_at, evaluate_global_schedule,
};
use checklist_store_integrations::{
    CheckRunCounts, CheckRunRecord, CheckRunScopeKind, CheckRunState, CheckRunTrigger,
    CheckRunWaitReason, ConnectionRecord, ConnectionState, EpicMode,
    InstallationIntegrationSettings, IntegrationLinkRecord, LinkHealthState, LinkState,
};
use serde_json::json;
use time::{Duration, OffsetDateTime};

fn base_time() -> OffsetDateTime {
    OffsetDateTime::from_unix_timestamp(1_800_000_000).expect("valid timestamp")
}

fn sample_settings(hours: Option<f64>, rev: i64) -> InstallationIntegrationSettings {
    InstallationIntegrationSettings {
        check_interval_hours: hours,
        settings_revision: rev,
    }
}

fn sample_run(
    trigger: CheckRunTrigger,
    state: CheckRunState,
    started_at: OffsetDateTime,
    finished_at: Option<OffsetDateTime>,
) -> CheckRunRecord {
    CheckRunRecord {
        id: "run-1".into(),
        scope_kind: CheckRunScopeKind::Global,
        project_id: None,
        trigger,
        triggered_by: "service:integration-check".into(),
        state,
        wait_reason: None,
        links_total: 2,
        links_done: 2,
        current_scope: None,
        counts: CheckRunCounts {
            new: 3,
            skipped: 1,
            carried_over: 0,
            failed: 0,
        },
        per_link_results: Vec::new(),
        started_at: Some(started_at),
        finished_at,
        created_at: started_at,
    }
}

fn sample_conn(
    id: &str,
    state: ConnectionState,
    reason: Option<IntegrationReasonCode>,
) -> ConnectionRecord {
    let now = base_time();
    ConnectionRecord {
        id: id.into(),
        provider_id: "github".into(),
        host: "github.com".into(),
        account_display: "bot@acme".into(),
        setup_method: SetupMethodKind::VaultReference,
        credential_kind: CredentialKind::VaultReference,
        has_ciphertext: false,
        credential_key_version: None,
        vault_secret_name: Some("TOP_SECRET_VAULT_NAME".into()),
        granted_scopes: vec!["issues:write".into()],
        missing_permissions: Vec::new(),
        permission_summary: "Issues".into(),
        state,
        reason_code: reason,
        expires_at: None,
        last_checked_at: Some(now),
        revision: 1,
        created_at: now,
        created_by: "owner:chris".into(),
        updated_at: now,
        revoked_at: None,
    }
}

fn sample_link(
    id: &str,
    project_id: &str,
    conn_id: &str,
    state: LinkState,
    health: LinkHealthState,
    err: Option<IntegrationReasonCode>,
) -> IntegrationLinkRecord {
    let now = base_time();
    IntegrationLinkRecord {
        id: id.into(),
        connection_id: conn_id.into(),
        provider_id: "github".into(),
        host: "github.com".into(),
        external_scope: format!("acme/{id}"),
        scope_display: format!("acme/{id}"),
        visibility: ExternalVisibility::Private,
        project_id: project_id.into(),
        epic_mode: EpicMode::CreateOnFirstItem,
        epic_id: None,
        epic_name_template: None,
        triage_id: None,
        filters: LinkFilterConfig::default(),
        start_mode: StartMode::AllOpen,
        start_mode_locked: true,
        initial_cutoff_at: None,
        write_back_config: json!({}),
        activity_notes_enabled: true,
        per_run_cap: 25,
        has_webhook_secret: false,
        state,
        health_state: health,
        last_error_code: err,
        cursor_state: LinkCursorState::default(),
        last_run_summary: None,
        revision: 1,
        created_at: now,
        created_by: "owner:chris".into(),
        updated_at: now,
        removed_at: None,
    }
}

#[test]
fn schedule_predicate_respects_interval_bounds_and_off_state() {
    let now = base_time();
    let default_cfg = sample_settings(Some(48.0), 1);
    assert_eq!(
        evaluate_global_schedule(default_cfg, None, true, WriteAdmissionStatus::Open, now),
        ScheduleEvaluation::DueNow
    );
    assert_eq!(
        evaluate_global_schedule(
            sample_settings(None, 2),
            None,
            true,
            WriteAdmissionStatus::Open,
            now
        ),
        ScheduleEvaluation::Skip(ScheduleSkipReason::Disabled)
    );
    assert_eq!(
        evaluate_global_schedule(
            sample_settings(Some(0.099), 2),
            None,
            true,
            WriteAdmissionStatus::Open,
            now
        ),
        ScheduleEvaluation::Skip(ScheduleSkipReason::InvalidInterval)
    );
    assert_eq!(
        evaluate_global_schedule(default_cfg, None, false, WriteAdmissionStatus::Open, now),
        ScheduleEvaluation::Skip(ScheduleSkipReason::NoEligibleLinks)
    );
    assert_eq!(
        evaluate_global_schedule(
            default_cfg,
            None,
            true,
            WriteAdmissionStatus::Closed(CheckRunWaitReason::BackupCapture),
            now
        ),
        ScheduleEvaluation::Skip(ScheduleSkipReason::AdmissionClosed(
            CheckRunWaitReason::BackupCapture
        ))
    );
}

#[test]
fn schedule_predicate_enforces_interval_and_one_hour_failed_retry_wait() {
    let t0 = base_time();
    for (hours, seconds) in [
        (0.1, 360),
        (0.125, 450),
        (1.5, 5400),
        (23.75, 85500),
        (48.0, 172800),
        (720.0, 2592000),
    ] {
        assert_interval_boundary(t0, hours, seconds);
    }
    assert_failed_auto_retry_cooldown(sample_settings(Some(0.1), 1), t0);
}

fn assert_interval_boundary(t0: OffsetDateTime, hours: f64, seconds: i64) {
    let cfg = sample_settings(Some(hours), 1);
    let succeeded = sample_run(
        CheckRunTrigger::Schedule,
        CheckRunState::Succeeded,
        t0,
        Some(t0 + Duration::minutes(2)),
    );
    let expected_due = t0 + Duration::seconds(seconds);
    assert_eq!(
        evaluate_global_schedule(
            cfg,
            Some(&succeeded),
            true,
            WriteAdmissionStatus::Open,
            expected_due - Duration::seconds(1),
        ),
        ScheduleEvaluation::Skip(ScheduleSkipReason::IntervalNotElapsed {
            next_run_at: expected_due,
        })
    );
    assert_eq!(
        evaluate_global_schedule(
            cfg,
            Some(&succeeded),
            true,
            WriteAdmissionStatus::Open,
            expected_due,
        ),
        ScheduleEvaluation::DueNow
    );
}

fn assert_failed_auto_retry_cooldown(cfg: InstallationIntegrationSettings, t0: OffsetDateTime) {
    let failed = sample_run(
        CheckRunTrigger::Schedule,
        CheckRunState::Failed,
        t0,
        Some(t0 + Duration::minutes(1)),
    );
    let retry_due = t0 + Duration::minutes(1) + Duration::seconds(FAILED_AUTO_CHECK_RETRY_SECONDS);
    assert_eq!(
        evaluate_global_schedule(
            cfg,
            Some(&failed),
            true,
            WriteAdmissionStatus::Open,
            retry_due - Duration::seconds(1),
        ),
        ScheduleEvaluation::Skip(ScheduleSkipReason::IntervalNotElapsed {
            next_run_at: retry_due,
        })
    );
    assert_eq!(
        evaluate_global_schedule(
            cfg,
            Some(&failed),
            true,
            WriteAdmissionStatus::Open,
            retry_due,
        ),
        ScheduleEvaluation::DueNow
    );
}

#[test]
fn classify_edge_error_separates_account_and_link_failures() {
    let account_codes = [
        IntegrationReasonCode::CredentialRejected,
        IntegrationReasonCode::CredentialExpired,
        IntegrationReasonCode::PermissionMissing,
        IntegrationReasonCode::ApprovalPending,
        IntegrationReasonCode::InstallationMissing,
        IntegrationReasonCode::VaultUnavailable,
    ];
    for code in account_codes {
        let err = EdgeClientError::EdgeRefused {
            status: 422,
            code: "REFUSED".into(),
            reason_code: Some(code),
            missing_permissions: vec!["issues:write".into()],
            retry_after_at: None,
            message: "denied".into(),
        };
        assert_eq!(classify_edge_error(&err), code);
        assert!(code.is_account_level());
    }
    let scope_err = EdgeClientError::EdgeRefused {
        status: 404,
        code: "NOT_FOUND".into(),
        reason_code: Some(IntegrationReasonCode::ScopeNotFound),
        missing_permissions: Vec::new(),
        retry_after_at: None,
        message: "missing".into(),
    };
    assert_eq!(
        classify_edge_error(&scope_err),
        IntegrationReasonCode::ScopeNotFound
    );
    assert!(!IntegrationReasonCode::ScopeNotFound.is_account_level());
    assert_eq!(
        classify_edge_error(&EdgeClientError::TransportUnavailable),
        IntegrationReasonCode::ProviderUnreachable
    );
}

fn sample_diagnostics_input(t0: OffsetDateTime) -> DiagnosticsInput {
    let last_run = sample_run(
        CheckRunTrigger::Schedule,
        CheckRunState::Succeeded,
        t0,
        Some(t0 + Duration::minutes(3)),
    );
    let conn_ok = sample_conn("c-ok", ConnectionState::Active, None);
    let conn_bad = sample_conn(
        "c-bad",
        ConnectionState::NeedsAttention,
        Some(IntegrationReasonCode::CredentialExpired),
    );
    let links = vec![
        sample_link(
            "l-paused",
            "proj-b",
            "c-ok",
            LinkState::PausedRestore,
            LinkHealthState::Healthy,
            None,
        ),
        sample_link(
            "l-bad-conn",
            "proj-a",
            "c-bad",
            LinkState::Active,
            LinkHealthState::Healthy,
            None,
        ),
        sample_link(
            "l-missing",
            "proj-a",
            "c-ok",
            LinkState::Active,
            LinkHealthState::NeedsAttention,
            Some(IntegrationReasonCode::ScopeNotFound),
        ),
    ];
    DiagnosticsInput {
        settings: sample_settings(Some(24.0), 4),
        last_run: Some(last_run),
        active_run: None,
        links,
        connections: vec![conn_ok, conn_bad],
    }
}

#[test]
fn diagnostics_projection_computes_schedule_counts_and_omits_secrets_or_urls() {
    let t0 = base_time();
    let now = t0 + Duration::hours(2);
    let input = sample_diagnostics_input(t0);
    let diag = build_integration_diagnostics(&input, now);
    assert_eq!(
        (diag.interval_hours, diag.settings_revision),
        (Some(24.0), 4)
    );
    assert_eq!(diag.paused_restore_count, 1);
    assert_eq!(
        diag.next_automatic_run_at,
        compute_next_automatic_run_at(input.settings, input.last_run.as_ref(), true, now)
    );
    assert_eq!(diag.links.len(), 3);
    assert_eq!(
        diag.links[0].reason_code,
        Some(IntegrationReasonCode::CredentialExpired)
    );
    assert_eq!(
        diag.links[1].reason_code,
        Some(IntegrationReasonCode::ScopeNotFound)
    );
    assert_eq!(
        diag.links[2].reason_code,
        Some(IntegrationReasonCode::PausedAfterRestore)
    );

    let serialized = serde_json::to_string(&diag).expect("serialize diagnostics");
    assert!(!serialized.contains("TOP_SECRET_VAULT_NAME"));
    assert!(!serialized.contains("https://"));
    assert!(!serialized.contains("http://"));
}

#[test]
fn stale_running_check_run_does_not_wedge_automatic_schedule() {
    let t0 = base_time();
    let cfg = sample_settings(Some(24.0), 1);
    let running = sample_run(CheckRunTrigger::Schedule, CheckRunState::Running, t0, None);
    let eval =
        |at| evaluate_global_schedule(cfg, Some(&running), true, WriteAdmissionStatus::Open, at);
    assert_eq!(
        eval(t0 + Duration::minutes(10)),
        ScheduleEvaluation::Skip(ScheduleSkipReason::AlreadyActive)
    );
    let stale_now = t0 + Duration::hours(2);
    assert_eq!(eval(stale_now), ScheduleEvaluation::DueNow);
    assert_eq!(
        compute_next_automatic_run_at(cfg, Some(&running), true, stale_now),
        Some(stale_now)
    );
}
