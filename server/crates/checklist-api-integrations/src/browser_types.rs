//! Dedicated secret-free DTOs and projection builders for `GET /v1/integrations` (`CL-757`, §7.5).

use std::collections::BTreeMap;

use checklist_integration_core as core;
use checklist_store_integrations as store;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::{OffsetDateTime, serde::rfc3339, serde::rfc3339::option as opt_rfc3339};

use crate::IntegrationApiService;
use crate::queries::is_active_run;
use crate::types::slice_run_results;

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserIntegrationsQuery {
    pub limit: Option<u32>,
    pub cursor: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BrowserIntegrationsRead {
    pub body: BrowserIntegrationsResponse,
    pub etag: String,
    pub cache_control: &'static str,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct BrowserIntegrationsResponse {
    pub schema_version: u32,
    pub providers: Vec<BrowserProviderMeta>,
    pub accounts: Vec<BrowserAccountView>,
    pub links: Vec<BrowserLinkView>,
    pub interval_hours: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run: Option<BrowserCheckRunView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_run_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_run: Option<BrowserCheckRunView>,
    pub paused_restore_count: u64,
    pub has_more: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

impl BrowserIntegrationsResponse {
    pub(crate) fn empty() -> Self {
        Self {
            schema_version: 1,
            ..Default::default()
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct BrowserProviderMeta {
    pub id: String,
    pub display_name: String,
    pub category: core::ProviderCategory,
    pub item_noun: core::DisplayNoun,
    pub scope_noun: core::DisplayNoun,
    pub host_allowlist_templates: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct BrowserAccountView {
    pub id: String,
    pub provider_id: String,
    pub host: String,
    pub account_display: String,
    pub state: store::ConnectionState,
    pub revision: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<core::IntegrationReasonCode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "opt_rfc3339")]
    pub expires_at: Option<OffsetDateTime>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "opt_rfc3339")]
    pub last_checked_at: Option<OffsetDateTime>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct BrowserLinkView {
    pub id: String,
    pub connection_id: String,
    pub provider_id: String,
    pub host: String,
    pub external_scope: String,
    pub scope_display: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_url: Option<String>,
    pub visibility: core::ExternalVisibility,
    pub project_id: String,
    pub epic_mode: store::EpicMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epic_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epic_name: Option<String>,
    pub start_mode: core::StartMode,
    pub activity_notes_enabled: bool,
    pub per_run_cap: i32,
    pub state: store::LinkState,
    pub health_state: store::LinkHealthState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error_code: Option<core::IntegrationReasonCode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_summary: Option<Value>,
    pub revision: i64,
    #[serde(with = "rfc3339")]
    pub updated_at: OffsetDateTime,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct BrowserCheckRunView {
    pub id: String,
    #[serde(with = "rfc3339")]
    pub created_at: OffsetDateTime,
    pub scope_kind: store::CheckRunScopeKind,
    pub trigger: store::CheckRunTrigger,
    pub state: store::CheckRunState,
    pub links_total: i32,
    pub links_done: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_reason: Option<store::CheckRunWaitReason>,
    pub per_link_results: Vec<store::CheckRunLinkResult>,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "opt_rfc3339")]
    pub started_at: Option<OffsetDateTime>,
    pub counts: store::CheckRunCounts,
    #[serde(default, skip_serializing_if = "Option::is_none", with = "opt_rfc3339")]
    pub finished_at: Option<OffsetDateTime>,
}

pub(crate) fn build_browser_link(
    svc: &IntegrationApiService,
    r: store::IntegrationLinkRecord,
    epics: &BTreeMap<(String, String), String>,
) -> BrowserLinkView {
    let epic_name = r
        .epic_id
        .as_ref()
        .and_then(|e| epics.get(&(r.project_id.clone(), e.clone())).cloned());
    let scope_url = validated_scope_url(svc, &r);
    BrowserLinkView {
        id: r.id,
        connection_id: r.connection_id,
        provider_id: r.provider_id,
        host: r.host,
        external_scope: r.external_scope,
        scope_display: r.scope_display,
        scope_url,
        visibility: r.visibility,
        project_id: r.project_id,
        epic_mode: r.epic_mode,
        epic_id: r.epic_id,
        epic_name,
        start_mode: r.start_mode,
        activity_notes_enabled: r.activity_notes_enabled,
        per_run_cap: r.per_run_cap,
        state: r.state,
        health_state: r.health_state,
        last_error_code: r.last_error_code,
        last_run_summary: r.last_run_summary,
        revision: r.revision,
        updated_at: r.updated_at,
    }
}

fn validated_scope_url(
    svc: &IntegrationApiService,
    r: &store::IntegrationLinkRecord,
) -> Option<String> {
    let m = svc.registry.manifest(&r.provider_id).ok()?;
    let h = if r.provider_id == "github" && r.host == "api.github.com" {
        "github.com"
    } else {
        r.host.as_str()
    };
    let sc = r.external_scope.trim().trim_matches('/');
    if !m.host_allowed(h, Some(&r.host))
        || sc.is_empty()
        || sc.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return None;
    }
    if r.provider_id == "sentry" {
        let (org, proj) = sc.split_once('/')?;
        Some(format!("https://{h}/organizations/{org}/projects/{proj}/"))
    } else {
        Some(format!("https://{h}/{sc}"))
    }
}

pub(crate) fn project_browser_runs(
    latest: Option<store::CheckRunRecord>,
    readable: &[String],
    visible: i32,
) -> (Option<BrowserCheckRunView>, Option<BrowserCheckRunView>) {
    let Some(run) = latest else {
        return (None, None);
    };
    let active = is_active_run(run.state);
    let (per_link_results, counts) = slice_run_results(run.per_link_results, readable);
    let links_done = per_link_results.len() as i32;
    let project_id = run.project_id.filter(|p| readable.iter().any(|r| r == p));
    let view = BrowserCheckRunView {
        id: run.id,
        scope_kind: run.scope_kind,
        project_id,
        trigger: run.trigger,
        state: run.state,
        wait_reason: run.wait_reason,
        links_total: visible.max(links_done),
        links_done,
        counts,
        per_link_results,
        started_at: run.started_at,
        finished_at: run.finished_at,
        created_at: run.created_at,
    };
    if active {
        (Some(view), None)
    } else {
        (None, Some(view))
    }
}
