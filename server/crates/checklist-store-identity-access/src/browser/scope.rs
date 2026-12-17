use super::{BrowserProjectGrant, BrowserRead};
use checklist_domain::identity::{
    Audience, BROWSER_PROJECT_LIMIT, BrowserCapability, browser_capabilities_valid,
};
use checklist_store_core::{AuthError, Error};
use checklist_store_identity_service::activity::{ActivitySubject, Coverage};
use serde_json::Value;
use sqlx::PgConnection;

type GrantRow = (String, i64, Option<String>, Value, i64, i64, i64);

pub(super) async fn browser_grants(
    db: &mut PgConnection,
    issuer: &str,
) -> Result<Vec<BrowserProjectGrant>, AuthError> {
    let rows: Vec<GrantRow> = sqlx::query_as(
        "SELECT project_id,generation,workspace_id,capabilities,project_revision,policy_revision,taxonomy_revision FROM (
           SELECT g.project_id::text,g.generation::bigint,g.workspace_id::text,
                  g.capabilities::jsonb,p.revision::bigint AS project_revision,
                  p.policy_revision::bigint,p.taxonomy_revision::bigint
           FROM checklist.project_grants g JOIN checklist.projects p ON p.id=g.project_id
           WHERE g.issuer_id=$1 AND g.revoked_at IS NULL AND NOT p.archived
           ORDER BY g.capabilities ? 'events_read' DESC,p.created_at DESC,p.id LIMIT $2) newest
         ORDER BY project_id",
    )
    .bind(issuer)
    .bind(BROWSER_PROJECT_LIMIT as i64)
    .fetch_all(db)
    .await?;
    rows.into_iter().map(decode_grant).collect()
}

fn decode_grant(row: GrantRow) -> Result<BrowserProjectGrant, AuthError> {
    let (project_id, generation, workspace_id, encoded, project_revision, policy_revision, taxonomy_revision) = row;
    let capabilities: Vec<_> = serde_json::from_value(encoded).map_err(|_| Error::Unauthorized)?;
    if workspace_id.is_some()
        || !browser_capabilities_valid(&capabilities)
        || capabilities.windows(2).any(|pair| pair[0] >= pair[1])
    {
        return Err(Error::Unauthorized.into());
    }
    Ok(BrowserProjectGrant {
        project_id,
        generation,
        capabilities,
        project_revision,
        policy_revision,
        taxonomy_revision,
        project_archived: false,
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
    let visible = reader
        .grants()
        .iter()
        .map(|grant| (grant.project_id.to_owned(), grant.generation))
        .collect();
    Coverage::browser(subject, scope, project, visible)
}

#[cfg(test)]
mod tests {
    use super::super::{BrowserProjectGrant, BrowserRead};
    use super::coverage;
    use checklist_domain::identity::{Audience, BrowserCapability};
    use checklist_store_core::Identity;
    use uuid::Uuid;

    fn reader(grants: Vec<(&str, Vec<BrowserCapability>)>) -> BrowserRead {
        BrowserRead {
            audience: Audience::Browser,
            id: "fixture-reader".into(),
            principal: "owner".into(),
            generation: 1,
            epoch: 1,
            family_id: Uuid::nil(),
            grants: grants
                .into_iter()
                .map(|(project_id, capabilities)| BrowserProjectGrant {
                    project_id: project_id.into(),
                    generation: 1,
                    capabilities,
                    project_revision: 1,
                    policy_revision: 1,
                    taxonomy_revision: 1,
                    project_archived: false,
                })
                .collect(),
            remaining_millis: 0,
        }
    }

    /// A project the reader sees without `events_read` still belongs to the
    /// stream authority, so swapping it for another resets an open stream.
    #[test]
    fn visible_projects_without_events_change_the_stream_authority() {
        use BrowserCapability::{EventsRead, ProjectsRead};
        let identity = Identity {
            server_id: Uuid::nil(),
            incarnation: Uuid::nil(),
        };
        let binding = |hidden: &str| {
            let read = reader(vec![
                ("events-project", vec![EventsRead, ProjectsRead]),
                (hidden, vec![ProjectsRead]),
            ]);
            coverage(&read, None, true).unwrap().binding(identity)
        };
        assert_ne!(binding("visible-a"), binding("visible-b"));
        assert_eq!(binding("visible-a"), binding("visible-a"));
    }

    /// Whether a reader can stream depends on its `events_read` grants, not on
    /// the visible bound: without any, a small and an oversized reader are
    /// refused alike (pre-CL-591 behaviour, `browser_reader/partial.rs`).
    #[test]
    fn a_reader_without_events_read_is_refused_at_any_grant_count() {
        use BrowserCapability::ProjectsRead;
        for count in [2, 33] {
            let ids: Vec<_> = (0..count).map(|n| format!("project-{n:02}")).collect();
            let read = reader(ids.iter().map(|id| (id.as_str(), vec![ProjectsRead])).collect());
            assert!(matches!(
                coverage(&read, None, true),
                Err(checklist_store_core::Error::Unauthorized)
            ));
        }
    }
}
