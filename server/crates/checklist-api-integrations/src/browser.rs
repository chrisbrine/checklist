//! Dedicated read-only browser projection helper for `GET /v1/integrations` (`CL-757`, §7.5).

use std::collections::{BTreeMap, BTreeSet};

use checklist_domain::identity::{Digest, encode_secret};
use checklist_integration_core::IntegrationReasonCode as Rc;
use checklist_store_core::Error as StoreError;
use checklist_store_integrations::{
    CheckRunScopeKind as Sk, ConnectionRecord, IntegrationLinkRecord, LinkState,
};
use serde_json::Value;

pub use crate::browser_types::{
    BrowserAccountView, BrowserCheckRunView, BrowserIntegrationsQuery, BrowserIntegrationsRead,
    BrowserIntegrationsResponse, BrowserLinkView, BrowserProviderMeta,
};

use crate::IntegrationApiService as Svc;
use crate::browser_types::{build_browser_link, project_browser_runs};
use crate::error::{ApiRes, bad};
use crate::queries::{compute_next_run_at, fetch_read_rows, load_scoped_links};

pub async fn browser_integrations_read(
    svc: &Svc,
    readable_pids: &[String],
    q: &BrowserIntegrationsQuery,
    binding: &Value,
) -> ApiRes<BrowserIntegrationsRead> {
    let limit = q.limit.unwrap_or(25);
    if !(1..=50).contains(&limit) {
        return Err(bad("limit", "limit must be 1..=50"));
    }
    if readable_pids.is_empty() {
        return finalize_read(BrowserIntegrationsResponse::empty(), binding);
    }

    let mut all = load_scoped_links(svc, readable_pids, None).await?;
    all.sort_by(|a, b| {
        a.project_id
            .cmp(&b.project_id)
            .then_with(|| a.id.cmp(&b.id))
    });
    let paused = all
        .iter()
        .filter(|l| l.state == LinkState::PausedRestore)
        .count() as u64;
    let vis = all.len() as i32;
    let (page, has_more, next_cursor) = paginate(all, limit as usize, q.cursor.as_deref())?;
    let epics = load_epic_names(svc, &page).await?;
    let accounts = load_accounts(svc, &page).await?;
    let providers = collect_providers(svc, &accounts, &page);
    let links = page
        .into_iter()
        .map(|l| build_browser_link(svc, l, &epics))
        .collect();

    let store = svc.store.integrations();
    let cfg = store.get_installation_settings().await?;
    let latest = store.latest_check_run(Sk::Global, None).await?;
    let (active_run, last_run) = project_browser_runs(latest.clone(), readable_pids, vis);
    let next_run_at = if vis > 0 {
        compute_next_run_at(svc, cfg.check_interval_hours, latest.as_ref()).await?
    } else {
        None
    };
    let body = BrowserIntegrationsResponse {
        schema_version: 1,
        providers,
        accounts,
        links,
        interval_hours: cfg.check_interval_hours,
        last_run,
        next_run_at,
        active_run,
        paused_restore_count: paused,
        has_more,
        next_cursor,
    };
    finalize_read(body, binding)
}

fn finalize_read(
    body: BrowserIntegrationsResponse,
    binding: &Value,
) -> ApiRes<BrowserIntegrationsRead> {
    let d = Digest::canonical(&(binding, "browser_integrations_v1", &body))
        .map_err(StoreError::from)?;
    Ok(BrowserIntegrationsRead {
        body,
        etag: format!("\"1-{d}\""),
        cache_control: "no-store",
    })
}

fn paginate(
    links: Vec<IntegrationLinkRecord>,
    limit: usize,
    cursor: Option<&str>,
) -> ApiRes<(Vec<IntegrationLinkRecord>, bool, Option<String>)> {
    let decoded = cursor.map(decode_cursor).transpose()?;
    let pair = decoded.as_ref().map(|(p, i)| (p.as_str(), i.as_str()));
    let flt: Vec<_> = links
        .into_iter()
        .filter(|l| pair.is_none_or(|(p, i)| (l.project_id.as_str(), l.id.as_str()) > (p, i)))
        .collect();
    let has_more = flt.len() > limit;
    let page: Vec<_> = flt.into_iter().take(limit).collect();
    let next = has_more
        .then(|| {
            page.last()
                .map(|l| encode_secret(format!("{}|{}", l.project_id, l.id).as_bytes()))
        })
        .flatten();
    Ok((page, has_more, next))
}

fn decode_cursor(raw: &str) -> ApiRes<(String, String)> {
    let bytes = decode_b64url(raw).ok_or_else(|| bad("cursor", "invalid cursor"))?;
    let text = String::from_utf8(bytes).map_err(|_| bad("cursor", "invalid cursor"))?;
    let (p, i) = text
        .split_once('|')
        .filter(|(p, i)| !p.is_empty() && !i.is_empty())
        .ok_or_else(|| bad("cursor", "invalid cursor"))?;
    Ok((p.to_owned(), i.to_owned()))
}

fn decode_b64url(s: &str) -> Option<Vec<u8>> {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    if s.is_empty() || s.len() % 4 == 1 {
        return None;
    }
    let vals: Option<Vec<u32>> = s
        .bytes()
        .map(|b| TABLE.iter().position(|&c| c == b).map(|i| i as u32))
        .collect();
    let vals = vals?;
    let mut out = Vec::with_capacity(vals.len() * 3 / 4);
    for ch in vals.chunks(4) {
        let word = ch
            .iter()
            .enumerate()
            .fold(0u32, |a, (i, &v)| a | (v << (18 - 6 * i)));
        let keep = ch.len() - 1;
        if keep < 3 && (word & ((1 << (24 - 8 * keep)) - 1)) != 0 {
            return None;
        }
        for shift in [16, 8, 0].into_iter().take(keep) {
            out.push(((word >> shift) & 0xff) as u8);
        }
    }
    Some(out)
}

async fn load_accounts(
    svc: &Svc,
    links: &[IntegrationLinkRecord],
) -> ApiRes<Vec<BrowserAccountView>> {
    let refs: BTreeSet<&str> = links.iter().map(|l| l.connection_id.as_str()).collect();
    if refs.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<String> = refs.into_iter().map(str::to_owned).collect();
    let matched = svc
        .store
        .integrations()
        .get_connections_by_ids(&ids)
        .await?;
    Ok(matched.into_iter().map(to_account).collect())
}

fn to_account(r: ConnectionRecord) -> BrowserAccountView {
    let msg = (r.reason_code == Some(Rc::VaultUnavailable))
        .then(|| "The saved secret could not be read.".to_owned());
    BrowserAccountView {
        id: r.id,
        provider_id: r.provider_id,
        host: r.host,
        account_display: r.account_display,
        state: r.state,
        revision: r.revision,
        reason_code: r.reason_code,
        status_message: msg,
        expires_at: r.expires_at,
        last_checked_at: r.last_checked_at,
    }
}

fn collect_providers(
    svc: &Svc,
    accts: &[BrowserAccountView],
    links: &[IntegrationLinkRecord],
) -> Vec<BrowserProviderMeta> {
    let ids: BTreeSet<&str> = accts
        .iter()
        .map(|a| a.provider_id.as_str())
        .chain(links.iter().map(|l| l.provider_id.as_str()))
        .collect();
    ids.into_iter()
        .filter_map(|id| svc.registry.manifest(id).ok())
        .map(|m| BrowserProviderMeta {
            id: m.id.clone(),
            display_name: m.display_name.clone(),
            category: m.category,
            item_noun: m.item_noun.clone(),
            scope_noun: m.scope_noun.clone(),
            host_allowlist_templates: m.host_allowlist_templates.clone(),
        })
        .collect()
}

async fn load_epic_names(
    svc: &Svc,
    links: &[IntegrationLinkRecord],
) -> ApiRes<BTreeMap<(String, String), String>> {
    let pairs: Vec<(&str, &str)> = links
        .iter()
        .filter_map(|l| l.epic_id.as_deref().map(|e| (l.project_id.as_str(), e)))
        .collect();
    if pairs.is_empty() {
        return Ok(BTreeMap::new());
    }
    let pids: Vec<&str> = pairs.iter().map(|(p, _)| *p).collect();
    let eids: Vec<&str> = pairs.iter().map(|(_, e)| *e).collect();
    let sql = "SELECT project_id::text, id::text, name FROM checklist.epics WHERE project_id = ANY($1) AND id = ANY($2)";
    let rows: Vec<(String, String, String)> =
        fetch_read_rows(svc, sqlx::query_as(sql).bind(&pids).bind(&eids)).await?;
    Ok(rows.into_iter().map(|(p, id, n)| ((p, id), n)).collect())
}
