use crate::OverviewScope;
use checklist_domain::protocol::MAX_PROJECTS;
use checklist_store_core::Error;
use checklist_store_workspace_queries::scoped_projects;
use sqlx::PgConnection;
use std::collections::BTreeSet;

/// Resolve the active project ceiling once, then intersect every capability
/// with that same set. Different grants cannot extend each other's coverage.
pub(crate) struct ResolvedSlices {
    pub(crate) ticket_projects: Vec<String>,
    pub(crate) detail_projects: Vec<String>,
    pub(crate) request_projects: Vec<String>,
}

pub(crate) async fn resolve_slices(
    db: &mut PgConnection,
    scope: &OverviewScope<'_>,
) -> Result<ResolvedSlices, Error> {
    let grants = &scope.slices;
    let allowed: Vec<String> = grants.projects.iter().map(|id| (*id).to_owned()).collect();
    let mut projects = scoped_projects(db, &allowed, scope.project, false, scope.audience).await?;
    if scope.project.is_some() && projects.is_empty() {
        return Err(Error::CapabilityForbidden);
    }
    projects.truncate(MAX_PROJECTS);
    let ticket_projects = intersect(&projects, grants.tickets);
    Ok(ResolvedSlices {
        detail_projects: intersect(&ticket_projects, grants.ticket_detail),
        request_projects: intersect(&projects, grants.requests),
        ticket_projects,
    })
}

fn intersect(active: &[String], permitted: &[&str]) -> Vec<String> {
    let allowed: BTreeSet<_> = permitted.iter().copied().collect();
    active
        .iter()
        .filter(|id| allowed.contains(id.as_str()))
        .cloned()
        .collect()
}
