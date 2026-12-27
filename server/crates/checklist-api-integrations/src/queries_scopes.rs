//! Query handler for `integration_scopes_list` (§7.2–§7.3).

use std::collections::BTreeMap;

use checklist_domain::identity::{Audience as A, Permission, identifier_valid};
use checklist_integration_core::{ExternalScope, ScopePage};
use checklist_integration_edge::{EdgeOperation, EdgeOperationResult};
use checklist_store_core::Error as StoreError;
use checklist_store_identity_service::assembly::authorization::grants;
use checklist_store_integrations::ConnectionRecord;
use checklist_store_projects::{project as load_project, workspace};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::IntegrationApiService as Svc;
use crate::auth::{
    AuthenticatedCaller, authenticate_caller, credential_identity, filter_rule_allowed_projects,
    parse_client_audience, setup_authority_required, worker_action,
};
use crate::commands::edge_validate::{execute_edge, load_usable_connection_credential};
use crate::error::{ApiError, ApiRes, bad, bad_edge_reply};
use crate::queries::{fetch_read_rows, parse_args, validate_opt_project_id};
use crate::suggestions::{WorkspaceSuggestionHints, suggest_scopes};
use crate::types::ScopeListItem;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScopesListArgs {
    connection_id: String,
    project_id: Option<String>,
    query: Option<String>,
    cursor: Option<String>,
    #[serde(default = "def_limit")]
    limit: u32,
    #[serde(default)]
    git_remotes: Vec<String>,
    workspace_slug: Option<String>,
}
const fn def_limit() -> u32 {
    50
}

pub(crate) async fn integration_scopes_list(svc: &Svc, access: &str, args: &Value) -> ApiRes {
    let i: ScopesListArgs = parse_args(args)?;
    validate_opt_project_id(i.project_id.as_deref())?;
    if !identifier_valid(&i.connection_id) {
        return Err(bad("connection_id", "invalid connection_id"));
    }
    let pid = i.project_id.as_deref();
    let (caller, visible_pids) = authorize_scopes(svc, access, &i.connection_id, pid).await?;
    let (conn, page) = fetch_edge_scopes(svc, &i).await?;
    let hints = build_hints(svc, access, &i).await?;
    let mut sugs = suggest_scopes(&conn.provider_id, &conn.host, &page.scopes, &hints);
    let see_all = caller.is_owner() || caller.is_orchestrator;
    let linked = load_linked(svc, &conn, &page.scopes, see_all, &visible_pids).await?;
    for sug in &mut sugs {
        if let Some((x, y)) = linked.get(&sug.canonical_id.to_ascii_lowercase()) {
            sug.linked_project_id = Some(x.clone());
            sug.linked_project_name = Some(y.clone());
        }
    }
    let scopes: Vec<_> = page
        .scopes
        .into_iter()
        .map(|scope| {
            let p = linked.get(&scope.canonical_id.to_ascii_lowercase());
            ScopeListItem {
                scope,
                linked_project_id: p.map(|(x, _)| x.clone()),
                linked_project_name: p.map(|(_, y)| y.clone()),
            }
        })
        .collect();
    let mut out = json!({ "connection_id": conn.id, "provider_id": conn.provider_id, "scopes": scopes, "suggestions": sugs, "has_more": page.has_more });
    if let Some(c) = page.next_cursor {
        out["next_cursor"] = json!(c);
    }
    Ok(out)
}

async fn fetch_edge_scopes(svc: &Svc, i: &ScopesListArgs) -> ApiRes<(ConnectionRecord, ScopePage)> {
    let (conn, cred) = load_usable_connection_credential(svc, &i.connection_id).await?;
    let op = EdgeOperation::ListScopes {
        query: i.query.clone(),
        cursor: i.cursor.clone(),
        limit: i.limit.clamp(1, 100),
    };
    let EdgeOperationResult::ListScopes(page) =
        execute_edge(svc, &conn.provider_id, None, cred, op).await?
    else {
        return Err(bad_edge_reply());
    };
    Ok((conn, page))
}

async fn load_linked(
    svc: &Svc,
    conn: &ConnectionRecord,
    scopes: &[ExternalScope],
    see_all: bool,
    visible_pids: &[String],
) -> ApiRes<BTreeMap<String, (String, String)>> {
    if scopes.is_empty() {
        return Ok(BTreeMap::new());
    }
    let ids: Vec<String> = scopes
        .iter()
        .map(|s| s.canonical_id.to_ascii_lowercase())
        .collect();
    let sql = "SELECT lower(l.external_scope), l.project_id::text, p.name FROM checklist.integration_links l \
               JOIN checklist.projects p ON p.id = l.project_id WHERE l.provider_id = $1 AND l.host = $2 \
               AND l.removed_at IS NULL AND lower(l.external_scope) = ANY($3)";
    let q = sqlx::query_as(sql)
        .bind(&conn.provider_id)
        .bind(&conn.host)
        .bind(&ids);
    let rows: Vec<(String, String, String)> = fetch_read_rows(svc, q).await?;
    Ok(rows
        .into_iter()
        .filter(|(_, p, _)| see_all || visible_pids.iter().any(|v| v == p))
        .map(|(s, p, n)| (s, (p, n)))
        .collect())
}

async fn authorize_scopes(
    svc: &Svc,
    access: &str,
    cid: &str,
    pid: Option<&str>,
) -> ApiRes<(AuthenticatedCaller, Vec<String>)> {
    let caller = authenticate_caller(&svc.identity, access).await?;
    if caller.is_owner() || caller.is_orchestrator {
        if let Some(p) = pid
            && caller.is_owner()
        {
            let (mut tx, s) = svc.identity.scoped_snapshot(access, A::Owner).await?;
            grants(&mut tx, &credential_identity(&s), Some(p), None).await?;
            tx.commit().await.map_err(StoreError::from)?;
        }
        return Ok((caller, pid.into_iter().map(str::to_owned).collect()));
    }
    let pids = authorize_agent_scope(svc, access, cid, pid).await?;
    Ok((caller, pids))
}

async fn authorize_agent_scope(
    svc: &Svc,
    access: &str,
    cid: &str,
    pid: Option<&str>,
) -> ApiRes<Vec<String>> {
    let (mut tx, s) = svc.identity.scoped_snapshot(access, A::Agent).await?;
    let act = worker_action("integration_scopes_list", Permission::Read);
    let pids: Vec<String> = grants(&mut tx, &credential_identity(&s), None, Some(act))
        .await?
        .into_iter()
        .map(|(p, _)| p)
        .collect();
    if let Some(p) = pid
        && !pids.iter().any(|x| x == p)
    {
        return Err(ApiError::forbidden("project_id not authorized"));
    }
    let rule_allowed = filter_rule_allowed_projects(&mut tx, &pids).await;
    tx.commit().await.map_err(StoreError::from)?;
    let store = svc.store.integrations();
    let _ = store.get_connection(cid).await?;
    let conn_links: Vec<_> = store
        .list_all_non_removed_links()
        .await?
        .into_iter()
        .filter(|l| l.connection_id == cid)
        .collect();
    if let Some(p) = pid
        && conn_links.iter().any(|l| l.project_id == p)
    {
        return Ok(vec![p.to_owned()]);
    }
    if rule_allowed.is_empty()
        || conn_links
            .iter()
            .any(|l| !pids.iter().any(|p| p == &l.project_id))
    {
        return Err(setup_authority_required("connection outside allowed scope"));
    }
    Ok(pid.map_or(pids, |p| vec![p.to_owned()]))
}

async fn build_hints(
    svc: &Svc,
    access: &str,
    i: &ScopesListArgs,
) -> ApiRes<WorkspaceSuggestionHints> {
    let mut h = WorkspaceSuggestionHints::default();
    for raw in &i.git_remotes {
        let pair = raw.split_once('=').filter(|(n, _)| {
            !n.is_empty()
                && n.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        });
        match pair {
            Some((n, u)) => h.git_remotes.push((Some(n.to_owned()), u.to_owned())),
            None => h.git_remotes.push((None, raw.to_owned())),
        }
    }
    if let Some(s) = i.workspace_slug.as_deref() {
        h.workspace_slugs.push(s.to_owned());
    }
    if let Some(pid) = i.project_id.as_deref() {
        load_project_slugs(svc, access, pid, &mut h).await?;
    }
    Ok(h)
}

async fn load_project_slugs(
    svc: &Svc,
    access: &str,
    pid: &str,
    h: &mut WorkspaceSuggestionHints,
) -> ApiRes<()> {
    let aud = parse_client_audience(access)?;
    let (mut tx, _) = svc.identity.scoped_snapshot(access, aud).await?;
    if let Ok(p) = load_project(&mut tx, pid).await {
        h.workspace_slugs.extend(
            ["name", "key_prefix"]
                .into_iter()
                .filter_map(|k| p[k].as_str().map(str::to_owned)),
        );
    }
    if let Ok(Some(ws)) = workspace::current(&mut tx, pid, false).await {
        h.workspace_slugs.push(ws.label);
    }
    tx.commit().await.map_err(StoreError::from)?;
    Ok(())
}
