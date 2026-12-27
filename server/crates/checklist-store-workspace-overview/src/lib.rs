//! Scoped Overview, Summary and Project Info display read projections (CL-865 F / 2A).

#[cfg(test)]
mod tests;

use checklist_domain::protocol::{ReadKind, ReadQuery};
use checklist_store_core::Error;
use checklist_store_ticket_browser::{ReaderRights, tickets::summary_many};
use checklist_store_workspace_queries::{SelectionAudience, requested_surfaces};
use checklist_wire_overview::ProjectInfo;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::HashMap;

pub const ICON_SQL: &str =
    "SELECT jsonb_build_object('object_id',o.id,'version',o.object_version::text,'sha256',encode(o.sha256,'hex'))
     FROM checklist.object_references r JOIN checklist.objects o ON o.id=r.object_id
     WHERE r.project_id=p.id AND r.ref_kind='project' AND r.ref_id=p.id AND r.representation='icon' AND r.active
       AND o.project_id=p.id AND o.state='available' ORDER BY o.object_version DESC,o.id LIMIT 1";

/// Per-slice authorized project lists resolved in the same primary snapshot.
pub struct OverviewSlices<'a> {
    pub projects: &'a [&'a str],
    pub tickets: &'a [&'a str],
    pub ticket_detail: &'a [&'a str],
    pub requests: &'a [&'a str],
}

/// Narrow transaction-scoped input passed by `checklist-store-project-access`.
pub struct OverviewScope<'a> {
    pub kind: ReadKind,
    pub audience: SelectionAudience,
    pub project: Option<&'a str>,
    pub slices: OverviewSlices<'a>,
    pub query: &'a ReadQuery,
}

pub fn is_overview_kind(kind: ReadKind) -> bool {
    matches!(
        kind,
        ReadKind::WorkspaceOverview | ReadKind::WorkspaceOverviewSummary
    )
}

/// Existing `GET /v1/projects/{p}` (and `?more=1`) display read moved from
/// `checklist-store-project-access`. Rejects `view=info` explicitly until CL-908 (2A) enables
/// extended Info fields.
pub async fn project_detail(
    db: &mut PgConnection,
    project: &str,
    query: &ReadQuery,
    audience: SelectionAudience,
) -> Result<Value, Error> {
    let _ = audience;
    if query.get("view") == Some("info") {
        return Err(Error::InvalidInput);
    }
    let sql = if query.has("more") {
        include_str!("projects_detail_more.sql")
    } else {
        include_str!("projects_detail.sql")
    };
    let raw: Value = sqlx::query_scalar(sql)
        .bind(project)
        .fetch_optional(db)
        .await?
        .ok_or(Error::NotFound)?;
    let parsed: ProjectInfo = serde_json::from_value(raw).map_err(|_| Error::Conflict)?;
    let item = serde_json::to_value(parsed).map_err(|_| Error::Conflict)?;
    Ok(json!({"schema_version": 1, "item": item}))
}

/// Authoritative browser/owner-web `TicketSummary` row hydration bridge for Overview search
/// (CL-901 Advice #5).
pub async fn summary_ticket_rows(
    db: &mut PgConnection,
    project: &str,
    task_ids: &[&str],
    rights: ReaderRights<'_>,
) -> Result<HashMap<String, Value>, Error> {
    if task_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let keys: Vec<(&str, &str)> = task_ids.iter().map(|id| (project, *id)).collect();
    let rows = summary_many(db, &keys, rights).await?;
    Ok(rows.into_iter().map(|((_, id), row)| (id, row)).collect())
}

/// Entry point for `/v1/workspace/overview` and `/v1/workspace/overview/summary`.
/// Validates per-slice rights and query shape now; rejects explicitly until CL-908 (2A) enables them.
pub async fn read_workspace(
    db: &mut PgConnection,
    scope: &OverviewScope<'_>,
) -> Result<Value, Error> {
    match scope.kind {
        ReadKind::WorkspaceOverview => {
            if scope.slices.tickets.is_empty() && scope.slices.projects.is_empty() {
                return Err(Error::CapabilityForbidden);
            }
            let surface = scope.query.get("surface").ok_or(Error::InvalidInput)?;
            let limit = scope
                .query
                .get("limit")
                .and_then(|v| v.parse::<i64>().ok());
            let _ = requested_surfaces(
                surface,
                scope.project,
                scope.query.get("cursor"),
                limit,
                scope.query.get("since"),
            )?;
            let _ = db;
            Err(Error::InvalidInput)
        }
        ReadKind::WorkspaceOverviewSummary => {
            if scope.slices.tickets.is_empty() && scope.slices.requests.is_empty() {
                return Err(Error::CapabilityForbidden);
            }
            if let Some(project) = scope.slices.tickets.first() {
                let rights = ReaderRights {
                    is_owner: scope.audience == SelectionAudience::Owner,
                    needs_you_projects: scope.slices.requests,
                    can_read_agents: false,
                    can_read_needs_you: !scope.slices.requests.is_empty(),
                };
                let _ = summary_ticket_rows(db, project, &[], rights).await?;
            }
            let _ = scope.slices.ticket_detail.len();
            Err(Error::InvalidInput)
        }
        _ => Err(Error::InvalidInput),
    }
}
