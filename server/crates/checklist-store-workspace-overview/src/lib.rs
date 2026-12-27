//! Scoped Overview, Summary and Project Info display read projections (CL-865 F / 2A).

mod cursor;
mod groups;
mod info;
mod project_rows;
mod queries;
mod scope;
mod summary;

#[cfg(test)]
mod tests;

use checklist_domain::protocol::{ReadKind, ReadQuery};
use checklist_store_core::Error;
use checklist_store_workspace_queries::SelectionAudience;
pub use cursor::OverviewCursorCodec;
use serde_json::Value;
use sqlx::PgConnection;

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

pub use info::project_detail;

/// Run in the primary snapshot that granted these slices. The dispatch layer
/// applies the response byte budget after wrapping the projection.
pub async fn read_workspace(
    db: &mut PgConnection,
    scope: &OverviewScope<'_>,
    codec: &dyn OverviewCursorCodec,
) -> Result<Value, Error> {
    match scope.kind {
        ReadKind::WorkspaceOverview => groups::read_overview(db, scope, codec).await,
        ReadKind::WorkspaceOverviewSummary => summary::read_summary(db, scope, codec).await,
        _ => Err(Error::InvalidInput),
    }
}
