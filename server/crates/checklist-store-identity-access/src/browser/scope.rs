use super::{BrowserProjectGrant, BrowserRead};
use checklist_domain::identity::{
    Audience, BROWSER_PROJECT_LIMIT, BrowserCapability, browser_capabilities_valid,
};
use checklist_store_core::{AuthError, Error};
use checklist_store_identity_service::activity::{ActivitySubject, Coverage};
use serde_json::Value;
use sqlx::PgConnection;

/// The reader's live grants, newest projects first up to the web's live-project
/// bound, returned in project order. Beyond the bound a project is hidden from
/// Checklist web rather than refusing the whole reader (CL-591; CL-592 raises it).
pub(super) async fn browser_grants(
    db: &mut PgConnection,
    issuer: &str,
) -> Result<Vec<BrowserProjectGrant>, AuthError> {
    let rows: Vec<(String, i64, Option<String>, Value)> = sqlx::query_as(
        "SELECT project_id,generation,workspace_id,capabilities FROM (
           SELECT g.project_id::text,g.generation::bigint,g.workspace_id::text,g.capabilities::jsonb
           FROM checklist.project_grants g JOIN checklist.projects p ON p.id=g.project_id
           WHERE g.issuer_id=$1 AND g.revoked_at IS NULL AND NOT p.archived
           ORDER BY p.created_at DESC,p.id LIMIT $2) newest ORDER BY project_id",
    )
    .bind(issuer)
    .bind(BROWSER_PROJECT_LIMIT as i64)
    .fetch_all(db)
    .await?;
    rows.into_iter().map(decode_grant).collect()
}

fn decode_grant(
    (project_id, generation, workspace, encoded): (String, i64, Option<String>, Value),
) -> Result<BrowserProjectGrant, AuthError> {
    let capabilities: Vec<_> = serde_json::from_value(encoded).map_err(|_| Error::Unauthorized)?;
    if workspace.is_some()
        || !browser_capabilities_valid(&capabilities)
        || capabilities.windows(2).any(|pair| pair[0] >= pair[1])
    {
        return Err(Error::Unauthorized.into());
    }
    Ok(BrowserProjectGrant {
        project_id,
        generation,
        capabilities,
    })
}

pub fn coverage(
    reader: &BrowserRead,
    project: Option<&str>,
    required: bool,
) -> Result<Coverage, Error> {
    if let Some(id) = project {
        reader.require(id, BrowserCapability::EventsRead)?;
    }
    let mut grants = reader
        .grants()
        .iter()
        .filter(|grant| project.is_none_or(|id| grant.project_id == id))
        .filter(|grant| grant.capabilities.contains(&BrowserCapability::EventsRead))
        .peekable();
    if required && grants.peek().is_none() {
        return Err(Error::Unauthorized);
    }
    let subject = ActivitySubject {
        audience: reader.audience,
        id: reader.issuer_id().to_owned(),
        principal: reader.principal.to_owned(),
        generation: reader.generation(),
        epoch: reader.epoch(),
    };
    if reader.audience == Audience::Owner {
        return Coverage::new(
            subject,
            grants
                .map(|grant| (grant.project_id.to_owned(), grant.generation))
                .collect(),
            None,
        );
    }
    let scope: Vec<_> = grants
        .map(|grant| {
            (
                grant.project_id.to_owned(),
                grant.generation,
                grant.capabilities.to_vec(),
            )
        })
        .collect();
    Coverage::browser(subject, scope, project)
}
