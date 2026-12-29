//! Shared query handlers for `integration_providers`, `integration_list`, `integration_status` (§7.2–§7.3).

use std::collections::{BTreeMap, BTreeSet};

use checklist_domain::identity::identifier_valid;
use checklist_store_core::{Error as StoreError, Lane};
use checklist_store_integrations::{
    CheckRunRecord, CheckRunScopeKind as Sk, CheckRunState as Cs, ConnectionRecord,
    IntegrationLinkRecord, LinkState,
};
use serde::Deserialize;
use serde_json::{Value, json};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use crate::IntegrationApiService as Svc;
use crate::auth::{authenticate_caller, authorized_read_projects, filter_rule_allowed_projects};
use crate::error::{ApiError, ApiRes, bad, bad_req};
use crate::queries_preview::integration_link_preview;
use crate::queries_scopes::integration_scopes_list;
use crate::sanitize::reject_raw_credentials_in_json;
use crate::types::{check_run_json, connection_json, link_json};

pub const INTEGRATION_QUERY_NAMES: &[&str] = &[
    "integration_providers",
    "integration_list",
    "integration_status",
    "integration_scopes_list",
    "integration_link_preview",
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProvidersArgs {
    include_disabled: Option<bool>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListArgs {
    project_id: Option<String>,
    provider_id: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StatusArgs {
    project_id: Option<String>,
}

pub async fn dispatch_query(svc: &Svc, access: &str, method: &str, args: &Value) -> ApiRes {
    reject_raw_credentials_in_json(args)?;
    match method {
        "integration_providers" => integration_providers(svc, access, args).await,
        "integration_list" => integration_list(svc, access, args).await,
        "integration_status" => integration_status(svc, access, args).await,
        "integration_scopes_list" => integration_scopes_list(svc, access, args).await,
        "integration_link_preview" => integration_link_preview(svc, access, args).await,
        _ => Err(ApiError::not_found("query")),
    }
}

async fn integration_providers(svc: &Svc, access: &str, args: &Value) -> ApiRes {
    let a: ProvidersArgs = parse_args(args)?;
    let _ = authenticate_caller(&svc.identity, access).await?;
    let mut ps = svc.registry.manifests();
    if !a.include_disabled.unwrap_or(true) {
        ps.retain(|x| x.enabled);
    }
    Ok(json!({ "registry_version": svc.registry.registry_version(), "providers": ps }))
}

async fn integration_list(svc: &Svc, access: &str, args: &Value) -> ApiRes {
    let a: ListArgs = parse_args(args)?;
    let (pid, prov) = (a.project_id.as_deref(), a.provider_id.as_deref());
    validate_opt_project_id(pid)?;
    if let Some(p) = prov {
        let _ = svc.registry.manifest(p)?;
    }
    let (caller, pids) =
        authorized_read_projects(&svc.identity, access, pid, "integration_list").await?;
    let links = load_scoped_links(svc, &pids, prov).await?;
    let show = caller.is_privileged();
    let principal = caller.subject.principal().to_owned();
    let cv = load_visible_connections(svc, prov, show, &principal, &pids, &links).await?;
    let lv: Vec<_> = links.into_iter().map(link_json).collect();
    Ok(json!({ "connections": cv, "links": lv }))
}

async fn load_visible_connections(
    svc: &Svc,
    prov: Option<&str>,
    show: bool,
    principal: &str,
    pids: &[String],
    links: &[IntegrationLinkRecord],
) -> ApiRes<Vec<Value>> {
    let store = svc.store.integrations();
    let conns = if show {
        store.list_all_connections(prov, None).await?
    } else {
        load_non_privileged_connections(svc, prov, pids, links).await?
    };
    let pending = load_pending_counts(svc, &conns).await?;
    Ok(conns
        .into_iter()
        .map(|c| {
            let n = pending.get(&c.id).copied().unwrap_or(0);
            let show_vault = show || c.created_by == principal;
            connection_json(c, show_vault, n)
        })
        .collect())
}

async fn load_non_privileged_connections(
    svc: &Svc,
    prov: Option<&str>,
    pids: &[String],
    links: &[IntegrationLinkRecord],
) -> ApiRes<Vec<ConnectionRecord>> {
    let store = svc.store.integrations();
    let (mut tx, _) = svc.store.primary().begin(Lane::Read).await?;
    let rule_ok = !filter_rule_allowed_projects(&mut tx, pids).await.is_empty();
    tx.commit().await.map_err(StoreError::from)?;
    if !rule_ok {
        let ref_ids: Vec<String> = links
            .iter()
            .map(|l| l.connection_id.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let mut conns = store.get_connections_by_ids(&ref_ids).await?;
        if let Some(p) = prov {
            conns.retain(|c| c.provider_id == p);
        }
        return Ok(conns);
    }
    let refs: BTreeSet<&str> = links.iter().map(|l| l.connection_id.as_str()).collect();
    let set: BTreeSet<&str> = pids.iter().map(String::as_str).collect();
    let foreign: BTreeSet<String> = store
        .list_all_non_removed_links()
        .await?
        .into_iter()
        .filter(|l| !set.contains(l.project_id.as_str()))
        .map(|l| l.connection_id)
        .collect();
    let mut conns = store.list_all_connections(prov, None).await?;
    conns.retain(|c| refs.contains(c.id.as_str()) || !foreign.contains(&c.id));
    Ok(conns)
}

async fn integration_status(svc: &Svc, access: &str, args: &Value) -> ApiRes {
    let a: StatusArgs = parse_args(args)?;
    let pid = a.project_id.as_deref();
    validate_opt_project_id(pid)?;
    let (caller, pids) =
        authorized_read_projects(&svc.identity, access, pid, "integration_status").await?;
    let cfg = svc.store.integrations().get_installation_settings().await?;
    let links = load_scoped_links(svc, &pids, None).await?;
    let full = (caller.is_owner() || caller.is_orchestrator) && pid.is_none();
    let allowed = (!full).then_some((pids.as_slice(), links.len() as i32));
    let (active, last, next) =
        load_status_runs(svc, pid, allowed, cfg.check_interval_hours).await?;
    let paused = links
        .iter()
        .filter(|l| l.state == LinkState::PausedRestore)
        .count() as u64;
    let lv: Vec<_> = links.into_iter().map(link_json).collect();
    Ok(json!({
        "interval_hours": wire_hours(cfg.check_interval_hours), "settings_revision": cfg.settings_revision,
        "last_run": last, "next_run_at": next, "active_run": active,
        "paused_restore_count": paused, "links": lv,
    }))
}

async fn load_status_runs(
    svc: &Svc,
    pid: Option<&str>,
    allowed: Option<(&[String], i32)>,
    hours: Option<f64>,
) -> ApiRes<(Option<Value>, Option<Value>, Option<String>)> {
    let store = svc.store.integrations();
    let global = store.latest_check_run(Sk::Global, None).await?;
    let proj = match pid {
        Some(p) => store.latest_check_run(Sk::Project, Some(p)).await?,
        None => None,
    };
    let (active, last) = select_runs(global.clone(), proj, allowed);
    let next = compute_next_run_at(svc, hours, global.as_ref()).await?;
    Ok((active, last, next))
}

pub(crate) async fn load_scoped_links(
    svc: &Svc,
    pids: &[String],
    prov: Option<&str>,
) -> ApiRes<Vec<IntegrationLinkRecord>> {
    let store = svc.store.integrations();
    let mut out = Vec::new();
    for pid in pids {
        let mut ls = store.list_links_for_project(pid).await?;
        if let Some(p) = prov {
            ls.retain(|l| l.provider_id == p);
        }
        out.extend(ls);
    }
    Ok(out)
}

fn select_runs(
    g: Option<CheckRunRecord>,
    p: Option<CheckRunRecord>,
    allowed: Option<(&[String], i32)>,
) -> (Option<Value>, Option<Value>) {
    let cs = [p, g];
    let active = cs
        .iter()
        .flatten()
        .find(|r| is_active_run(r.state))
        .cloned()
        .map(|r| check_run_json(r, allowed));
    let last = cs
        .iter()
        .flatten()
        .filter(|r| !is_active_run(r.state))
        .max_by_key(|r| r.created_at)
        .cloned()
        .map(|r| check_run_json(r, allowed));
    (active, last)
}

pub(crate) async fn fetch_read_rows<'q, O, A>(
    svc: &Svc,
    q: sqlx::query::QueryAs<'q, sqlx::Postgres, O, A>,
) -> ApiRes<Vec<O>>
where
    O: Send + Unpin + for<'r> sqlx::FromRow<'r, sqlx::postgres::PgRow>,
    A: 'q + Send + sqlx::IntoArguments<sqlx::Postgres>,
{
    let (mut tx, _) = svc.store.primary().begin(Lane::Read).await?;
    let rows = q.fetch_all(&mut *tx).await.map_err(StoreError::from)?;
    tx.commit().await.map_err(StoreError::from)?;
    Ok(rows)
}

async fn load_pending_counts(
    svc: &Svc,
    conns: &[ConnectionRecord],
) -> ApiRes<BTreeMap<String, i64>> {
    if conns.is_empty() {
        return Ok(BTreeMap::new());
    }
    let ids: Vec<&str> = conns.iter().map(|c| c.id.as_str()).collect();
    let sql = "SELECT connection_id::text, count(*)::bigint FROM checklist.integration_actions \
               WHERE connection_id = ANY($1) AND state IN ('pending', 'leased') GROUP BY connection_id";
    let rows: Vec<(String, i64)> = fetch_read_rows(svc, sqlx::query_as(sql).bind(&ids)).await?;
    Ok(rows.into_iter().collect())
}

pub(crate) const fn is_active_run(s: Cs) -> bool {
    matches!(s, Cs::Queued | Cs::Waiting | Cs::Running)
}

pub(crate) async fn compute_next_run_at(
    svc: &Svc,
    hours: Option<f64>,
    latest: Option<&CheckRunRecord>,
) -> ApiRes<Option<String>> {
    let Some(h) = hours else { return Ok(None) };
    if !svc.store.integrations().has_eligible_active_link().await? {
        return Ok(None);
    }
    let next = match latest {
        Some(run) if is_active_run(run.state) => return Ok(None),
        Some(run) => run.next_automatic_check(h),
        None => OffsetDateTime::now_utc(),
    };
    Ok(next.format(&Rfc3339).ok())
}

pub(crate) fn parse_args<T: serde::de::DeserializeOwned>(args: &Value) -> ApiRes<T> {
    let v = if args.is_null() {
        json!({})
    } else {
        args.clone()
    };
    serde_json::from_value(v).map_err(|_| bad_req("invalid arguments"))
}

pub(crate) fn validate_opt_project_id(pid: Option<&str>) -> ApiRes<()> {
    pid.is_none_or(identifier_valid)
        .then_some(())
        .ok_or_else(|| bad("project_id", "invalid project_id"))
}

/// Preserve integer JSON for existing whole-hour clients.
pub(crate) fn wire_hours(interval: Option<f64>) -> Value {
    match interval {
        Some(hours) if hours.fract() == 0.0 => Value::from(hours as i32),
        other => json!(other),
    }
}
