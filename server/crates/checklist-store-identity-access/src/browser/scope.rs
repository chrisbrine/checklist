use super::{BrowserProjectGrant, BrowserRead};
use checklist_domain::identity::{
    Audience, BROWSER_PROJECT_LIMIT, BrowserCapability, browser_capabilities_valid,
};
use checklist_store_core::{AuthError, Error};
use checklist_store_identity_service::activity::{ActivitySubject, Coverage};
use serde_json::Value;
use sqlx::PgConnection;

type GrantRow = (String, i64, Option<String>, Value, i64, i64, i64, bool);

pub(super) async fn browser_grants(
    db: &mut PgConnection,
    issuer: &str,
    include_archived: bool,
) -> Result<Vec<BrowserProjectGrant>, AuthError> {
    let rows: Vec<GrantRow> = sqlx::query_as(include_str!("browser_grants.sql"))
        .bind(issuer)
        .bind(BROWSER_PROJECT_LIMIT as i64)
        .bind(include_archived)
        .fetch_all(db)
        .await?;
    rows.into_iter().map(decode_grant).collect()
}

fn decode_grant(row: GrantRow) -> Result<BrowserProjectGrant, AuthError> {
    let (
        project_id,
        generation,
        workspace_id,
        encoded,
        project_revision,
        policy_revision,
        taxonomy_revision,
        project_archived,
    ) = row;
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
        project_archived,
    })
}

pub fn coverage(
    reader: &BrowserRead,
    project: Option<&str>,
    required: bool,
) -> Result<Coverage, Error> {
    if let Some(id) = project {
        reader.require_active(id, BrowserCapability::EventsRead)?;
    }
    let mut grants = reader
        .grants()
        .iter()
        .filter(|grant| !grant.project_archived)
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
        .filter(|grant| !grant.project_archived)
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

    fn reader(grants: Vec<(&str, Vec<BrowserCapability>, bool)>) -> BrowserRead {
        BrowserRead {
            audience: Audience::Browser,
            id: "fixture-reader".into(),
            principal: "owner".into(),
            generation: 1,
            epoch: 1,
            family_id: Uuid::nil(),
            grants: grants
                .into_iter()
                .map(|(project_id, capabilities, project_archived)| BrowserProjectGrant {
                    project_id: project_id.into(),
                    generation: 1,
                    capabilities,
                    project_revision: 1,
                    policy_revision: 1,
                    taxonomy_revision: 1,
                    project_archived,
                })
                .collect(),
            remaining_millis: 0,
        }
    }

    #[test]
    fn visible_projects_without_events_change_the_stream_authority() {
        use BrowserCapability::{EventsRead, ProjectsRead};
        let identity = Identity {
            server_id: Uuid::nil(),
            incarnation: Uuid::nil(),
        };
        let binding = |hidden: &str| {
            let read = reader(vec![
                ("events-project", vec![EventsRead, ProjectsRead], false),
                (hidden, vec![ProjectsRead], false),
            ]);
            coverage(&read, None, true).unwrap().binding(identity)
        };
        assert_ne!(binding("visible-a"), binding("visible-b"));
        assert_eq!(binding("visible-a"), binding("visible-a"));
    }

    #[test]
    fn a_reader_without_events_read_is_refused_at_any_grant_count() {
        use BrowserCapability::ProjectsRead;
        for count in [2, 33] {
            let ids: Vec<_> = (0..count).map(|n| format!("project-{n:02}")).collect();
            let read = reader(
                ids.iter()
                    .map(|id| (id.as_str(), vec![ProjectsRead], false))
                    .collect(),
            );
            assert!(matches!(
                coverage(&read, None, true),
                Err(checklist_store_core::Error::Unauthorized)
            ));
        }
    }

    #[test]
    fn archived_projects_are_excluded_from_event_coverage() {
        use BrowserCapability::{EventsRead, ProjectsRead};
        let read = reader(vec![
            ("active-p", vec![EventsRead, ProjectsRead], false),
            ("archived-p", vec![EventsRead, ProjectsRead], true),
        ]);
        assert!(matches!(
            coverage(&read, Some("archived-p"), true),
            Err(checklist_store_core::Error::Unauthorized)
        ));
        assert!(coverage(&read, Some("active-p"), true).is_ok());
        let only_archived = reader(vec![("archived-p", vec![EventsRead, ProjectsRead], true)]);
        assert!(matches!(
            coverage(&only_archived, None, true),
            Err(checklist_store_core::Error::Unauthorized)
        ));
    }
}
