//! Query handler for `integration_scopes_list` (§7.2–§7.3).

use std::collections::BTreeMap;

use checklist_domain::identity::{Audience as A, Digest, Permission, identifier_valid};
use checklist_integration_core::{ExternalScope, ScopePage, source::ScopeDiscovery};
use checklist_integration_edge::{EdgeOperation, EdgeOperationResult};
use checklist_integration_gitea::git_remote::{annotate_scopes, valid_owner};
use checklist_store_core::Error as StoreError;
use checklist_store_identity_service::assembly::authorization::grants;
use checklist_store_integrations::ConnectionRecord;
use checklist_store_projects::{cursor_token, project as load_project, workspace};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::IntegrationApiService as Svc;
use crate::auth::{
    authenticate_caller, credential_identity, filter_rule_allowed_projects, parse_client_audience,
    require_owner_audience, setup_authority_required, worker_action,
};
use crate::commands::edge_validate::{execute_edge, load_usable_connection_credential};
use crate::error::{ApiError, ApiRes, bad, bad_edge_reply};
use crate::queries::{fetch_read_rows, parse_args, validate_opt_project_id};
use crate::suggestions::{WorkspaceSuggestionHints, suggest_scopes};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ScopesListArgs {
    connection_id: String,
    project_id: Option<String>,
    query: Option<String>,
    organizations_only: Option<bool>,
    organization: Option<String>,
    #[serde(skip_serializing)]
    cursor: Option<String>,
    limit: Option<u32>,
    #[serde(default)]
    git_remotes: Vec<String>,
    workspace_slug: Option<String>,
}
fn validated(access: &str, args: &Value) -> ApiRes<ScopesListArgs> {
    let i: ScopesListArgs = parse_args(args)?;
    validate_opt_project_id(i.project_id.as_deref())?;
    if !identifier_valid(&i.connection_id) {
        return Err(bad("connection_id", "invalid connection_id"));
    }
    if i.organizations_only.is_some() || i.organization.is_some() {
        require_owner_audience(access)?;
    }
    if let Some(id) = &i.organization
        && (i.organizations_only == Some(true) || !valid_owner(id))
    {
        return Err(bad("organization", "expected one owner slug"));
    }
    Ok(i)
}

pub(crate) async fn integration_scopes_list(svc: &Svc, access: &str, args: &Value) -> ApiRes {
    let i = validated(access, args)?;
    let (all, visible, grant) = authorize_scopes(svc, access, &i).await?;
    let discover = i.organizations_only == Some(true) || i.organization.is_some();
    let (conn, page) = fetch_edge_scopes(svc, access, &i, grant, discover).await?;
    let mut out =
        json!({"connection_id":conn.id, "provider_id":conn.provider_id, "has_more":page.has_more});
    if let Some(c) = page.next_cursor {
        out["next_cursor"] = json!(c);
    }
    if i.organizations_only == Some(true) {
        out["organizations"] = json!(
            page.scopes
                .into_iter()
                .map(|s| json!({"id": s.canonical_id, "display_name": s.display_name}))
                .collect::<Vec<_>>()
        );
    } else {
        let hints = build_hints(svc, access, &i).await?;
        let mut sugs = suggest_scopes(&conn.provider_id, &conn.host, &page.scopes, &hints);
        let linked = load_linked(svc, &conn, &page.scopes, all, &visible).await?;
        out["scopes"] = json!(annotate_scopes(page.scopes, &mut sugs, &linked));
        out["suggestions"] = json!(sugs);
    }
    Ok(out)
}

async fn fetch_edge_scopes(
    svc: &Svc,
    access: &str,
    i: &ScopesListArgs,
    grant: Option<i64>,
    discovery: bool,
) -> ApiRes<(ConnectionRecord, ScopePage)> {
    let (conn, cred) = load_usable_connection_credential(svc, &i.connection_id).await?;
    let key = svc.identity.context_version_key();
    let session = Digest::hash(access.as_bytes()).to_string();
    let binding = json!({"scopes": i, "session": session, "grant": grant,
        "provider": conn.provider_id, "host": conn.host, "revision": conn.revision});
    let limit = i.limit.unwrap_or(50).clamp(1, 100);
    let query = i.query.clone();
    let op = if discovery {
        let open = |token: &str| cursor_token::open_json(&key, &binding, token);
        let raw = i.cursor.as_deref().map(open).transpose()?;
        let cursor = raw.and_then(|v| v.as_str().map(str::to_owned));
        EdgeOperation::DiscoverScopes(ScopeDiscovery {
            organization: i.organization.clone(),
            query,
            cursor,
            limit,
        })
    } else {
        EdgeOperation::ListScopes {
            query,
            cursor: i.cursor.clone(),
            limit,
        }
    };
    let EdgeOperationResult::ListScopes(mut page) =
        execute_edge(svc, &conn.provider_id, None, cred, op).await?
    else {
        return Err(bad_edge_reply());
    };
    if discovery {
        let current = svc.store.integrations().get_connection(&conn.id).await?;
        if current.revision != conn.revision || authorize_scopes(svc, access, i).await?.2 != grant {
            return Err(StoreError::CursorReset.into());
        }
        let seal = |c| cursor_token::seal_json(&key, &binding, &json!(c));
        page.next_cursor = page.next_cursor.map(seal).transpose()?;
    }
    Ok((conn, page))
}

/// Sentry Cloud routes by organization, but a link's stored host is part of its
/// item and command identity. Preserve that key even across removal and relinking.
/// New scopes use a single neutral key so concurrent creates hit the same unique index.
pub(crate) async fn scope_identity(
    db: &mut sqlx::PgConnection,
    conn: &ConnectionRecord,
    scope: &str,
) -> ApiRes<(String, Option<String>)> {
    let sql = "SELECT host, CASE WHEN removed_at IS NULL THEN project_id::text END
        FROM checklist.integration_links WHERE provider_id = $1
        AND (host = $2 OR provider_id = 'sentry') AND lower(external_scope) = $3
        ORDER BY removed_at DESC NULLS FIRST, id LIMIT 1";
    let identity = sqlx::query_as(sql)
        .bind(&conn.provider_id)
        .bind(&conn.host)
        .bind(scope.trim().to_ascii_lowercase())
        .fetch_optional(db)
        .await
        .map_err(StoreError::from)?;
    let default = match conn.provider_id.as_str() {
        "sentry" => "sentry.io",
        _ => &conn.host,
    };
    Ok(identity.unwrap_or_else(|| (default.to_owned(), None)))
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
               JOIN checklist.projects p ON p.id = l.project_id WHERE l.provider_id = $1 AND (l.host = $2 OR l.provider_id = 'sentry') \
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
    i: &ScopesListArgs,
) -> ApiRes<(bool, Vec<String>, Option<i64>)> {
    let caller = authenticate_caller(&svc.identity, access).await?;
    let pid = i.project_id.as_deref();
    if !caller.is_privileged() {
        let projects = authorize_agent_scope(svc, access, &i.connection_id, pid).await?;
        return Ok((false, projects, None));
    }
    let mut generation = None;
    if let Some(p) = pid
        && caller.is_owner()
    {
        let (mut tx, s) = svc.identity.scoped_snapshot(access, A::Owner).await?;
        let rows = grants(&mut tx, &credential_identity(&s), Some(p), None).await?;
        generation = rows.first().map(|r| r.1);
        tx.commit().await.map_err(StoreError::from)?;
    }
    Ok((true, Vec::new(), generation))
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
    let links = store.list_all_non_removed_links().await?;
    let conn_links = links.iter().filter(|l| l.connection_id == cid);
    if let Some(p) = pid
        && conn_links.clone().any(|l| l.project_id == p)
    {
        return Ok(vec![p.to_owned()]);
    }
    if rule_allowed.is_empty() || conn_links.clone().any(|l| !pids.contains(&l.project_id)) {
        return Err(setup_authority_required("connection outside allowed scope"));
    }
    Ok(pid.map_or(pids, |p| vec![p.to_owned()]))
}

async fn build_hints(
    svc: &Svc,
    access: &str,
    i: &ScopesListArgs,
) -> ApiRes<WorkspaceSuggestionHints> {
    let mut h = WorkspaceSuggestionHints::from_inputs(&i.git_remotes, i.workspace_slug.as_deref());
    let Some(pid) = i.project_id.as_deref() else {
        return Ok(h);
    };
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
    Ok(h)
}
