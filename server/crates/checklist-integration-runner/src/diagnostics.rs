//! `diagnostics_summary.integrations` projection (`docs/external-integrations.md` §3.3 #6).
//!
//! Strictly omits credentials, vault secret names, webhook secrets, and raw URLs.

use std::collections::BTreeMap;

use checklist_integration_core::IntegrationReasonCode;
use checklist_store_integrations::{
    CheckRunCounts, CheckRunRecord, CheckRunScopeKind, CheckRunState, CheckRunTrigger,
    CheckRunWaitReason, ConnectionRecord, ConnectionState, InstallationIntegrationSettings,
    IntegrationLinkRecord, LinkHealthState, LinkState,
};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use time::serde::rfc3339;
use time::serde::rfc3339::option as opt_rfc3339;

use crate::health::is_active_run_state;
use crate::schedule::{compute_next_automatic_run_at, has_active_link_with_active_connection};

/// Raw integration snapshot consumed by `build_integration_diagnostics`.
#[derive(Clone, Debug)]
pub struct DiagnosticsInput {
    pub settings: InstallationIntegrationSettings,
    pub last_run: Option<CheckRunRecord>,
    pub active_run: Option<CheckRunRecord>,
    pub links: Vec<IntegrationLinkRecord>,
    pub connections: Vec<ConnectionRecord>,
}

impl DiagnosticsInput {
    /// Construct a `DiagnosticsInput` by splitting a single `latest_check_run` record
    /// into `last_run` vs `active_run` based on run state.
    pub fn from_latest(
        settings: InstallationIntegrationSettings,
        latest: Option<CheckRunRecord>,
        links: Vec<IntegrationLinkRecord>,
        connections: Vec<ConnectionRecord>,
    ) -> Self {
        let (last_run, active_run) = split_latest_run(latest);
        Self {
            settings,
            last_run,
            active_run,
            links,
            connections,
        }
    }
}

/// Top-level `diagnostics_summary.integrations` JSON structure (§3.3 #6).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct IntegrationDiagnostics {
    pub interval_hours: Option<i32>,
    pub settings_revision: i64,
    pub last_run: Option<DiagnosticCheckRun>,
    #[serde(with = "opt_rfc3339")]
    pub next_automatic_run_at: Option<OffsetDateTime>,
    pub active_run: Option<DiagnosticCheckRun>,
    pub paused_restore_count: usize,
    pub links: Vec<DiagnosticLinkStatus>,
}

/// Sanitized check-run status entry inside `diagnostics_summary.integrations`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DiagnosticCheckRun {
    pub run_id: String,
    pub scope_kind: CheckRunScopeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    pub trigger: CheckRunTrigger,
    pub state: CheckRunState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_reason: Option<CheckRunWaitReason>,
    pub counts: CheckRunCounts,
    #[serde(with = "rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "opt_rfc3339")]
    pub started_at: Option<OffsetDateTime>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "opt_rfc3339")]
    pub finished_at: Option<OffsetDateTime>,
    pub links_total: i32,
    pub links_done: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_scope: Option<String>,
}

/// Sanitized per-link status inside `diagnostics_summary.integrations.links[]`.
/// Contains zero credentials, zero vault secret names, and zero raw URLs.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DiagnosticLinkStatus {
    pub link_id: String,
    pub project_id: String,
    pub provider_id: String,
    pub external_scope: String,
    pub state: LinkState,
    pub health_state: LinkHealthState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    connection_state: Option<ConnectionState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<IntegrationReasonCode>,
}

/// Build the sanitized `diagnostics_summary.integrations` JSON struct (§3.3 #6).
pub fn build_integration_diagnostics(
    input: &DiagnosticsInput,
    now: OffsetDateTime,
) -> IntegrationDiagnostics {
    let conn_map: BTreeMap<&str, &ConnectionRecord> = input
        .connections
        .iter()
        .map(|c| (c.id.as_str(), c))
        .collect();
    let eligible = has_active_link_with_active_connection(&input.links, &input.connections);
    let global_ref = latest_global_for_schedule(input);
    let next_automatic_run_at =
        compute_next_automatic_run_at(input.settings, global_ref, eligible, now);
    let paused_restore_count = input
        .links
        .iter()
        .filter(|l| l.state == LinkState::PausedRestore)
        .count();
    let mut links: Vec<DiagnosticLinkStatus> = input
        .links
        .iter()
        .map(|link| project_link(link, conn_map.get(link.connection_id.as_str()).copied()))
        .collect();
    links.sort_by(|a, b| {
        a.project_id
            .cmp(&b.project_id)
            .then_with(|| a.link_id.cmp(&b.link_id))
    });
    IntegrationDiagnostics {
        interval_hours: input.settings.check_interval_hours,
        settings_revision: input.settings.settings_revision,
        last_run: input.last_run.as_ref().map(project_run),
        next_automatic_run_at,
        active_run: input.active_run.as_ref().map(project_run),
        paused_restore_count,
        links,
    }
}

fn split_latest_run(
    latest: Option<CheckRunRecord>,
) -> (Option<CheckRunRecord>, Option<CheckRunRecord>) {
    match latest {
        Some(run) if is_active_run_state(run.state) => (None, Some(run)),
        other => (other, None),
    }
}

fn latest_global_for_schedule(input: &DiagnosticsInput) -> Option<&CheckRunRecord> {
    if let Some(active) = &input.active_run
        && active.scope_kind == CheckRunScopeKind::Global
    {
        return Some(active);
    }
    input
        .last_run
        .as_ref()
        .filter(|run| run.scope_kind == CheckRunScopeKind::Global)
}

fn project_run(run: &CheckRunRecord) -> DiagnosticCheckRun {
    DiagnosticCheckRun {
        run_id: run.id.clone(),
        scope_kind: run.scope_kind,
        project_id: run.project_id.clone(),
        trigger: run.trigger,
        state: run.state,
        wait_reason: run.wait_reason,
        counts: run.counts,
        created_at: run.created_at,
        started_at: run.started_at,
        finished_at: run.finished_at,
        links_total: run.links_total,
        links_done: run.links_done,
        current_scope: run.current_scope.clone(),
    }
}

fn project_link(
    link: &IntegrationLinkRecord,
    conn: Option<&ConnectionRecord>,
) -> DiagnosticLinkStatus {
    let conn_needs_attention = conn.is_some_and(|c| c.state == ConnectionState::NeedsAttention);
    let health_state =
        if link.health_state == LinkHealthState::NeedsAttention || conn_needs_attention {
            LinkHealthState::NeedsAttention
        } else {
            LinkHealthState::Healthy
        };
    let reason_code = if link.state == LinkState::PausedRestore {
        link.last_error_code
            .or(Some(IntegrationReasonCode::PausedAfterRestore))
    } else if link.last_error_code.is_some() {
        link.last_error_code
    } else if conn_needs_attention {
        conn.and_then(|c| c.reason_code)
    } else {
        None
    };
    DiagnosticLinkStatus {
        link_id: link.id.clone(),
        project_id: link.project_id.clone(),
        provider_id: link.provider_id.clone(),
        external_scope: link.external_scope.clone(),
        state: link.state,
        health_state,
        connection_state: conn.map(|c| c.state),
        reason_code,
    }
}
