//! CL-591: Checklist web sees every project the Mac app sees.

use super::*;
use crate::reader::{self, Reader};
use checklist_domain::identity::BrowserCapability;

/// The reader's live web scope: (project, grant generation, capabilities).
async fn web_grants(case: &Case, reader: &Reader) -> Vec<(String, i64, Vec<BrowserCapability>)> {
    let (_tx, read) = case
        .fixture
        .service
        .browser_snapshot(&reader.credentials.access_token, reader.peer())
        .await
        .unwrap();
    read.grants()
        .iter()
        .map(|grant| {
            (
                grant.project_id.clone(),
                grant.generation,
                grant.capabilities.clone(),
            )
        })
        .collect()
}

/// Pairing grants every project with every capability, whatever the approval named.
#[tokio::test]
async fn paired_reader_sees_every_project_with_every_capability() {
    let case = Case::new("claude", false, false).await;
    let reader = reader::enroll_all(&case.fixture).await;
    let projects: Vec<String> = sqlx::query_scalar(
        "SELECT id::text FROM checklist.projects WHERE NOT archived ORDER BY id",
    )
    .fetch_all(&case.fixture.pool)
    .await
    .unwrap();
    let grants = web_grants(&case, &reader).await;
    let granted: Vec<&str> = grants
        .iter()
        .map(|(project, _, _)| project.as_str())
        .collect();
    assert_eq!(granted, projects);
    assert!(
        projects.len() > 1,
        "the fixture holds more than the approved project"
    );
    assert!(
        grants
            .iter()
            .all(|(_, _, caps)| caps == &BrowserCapability::ALL)
    );
}

/// A created project joins every live reader, even one an operator narrowed,
/// and never a revoked reader.
#[tokio::test]
async fn created_project_joins_live_readers_but_not_revoked_ones() {
    let case = Case::new("claude", false, false).await;
    let narrowed = reader::enroll(&case.fixture).await;
    let revoked = reader::enroll_all(&case.fixture).await;
    case.fixture
        .service
        .revoke_browser_reader(&case.fixture.operator, revoked.revoke(None))
        .await
        .unwrap();
    let args = json!({"name":"Web parity fixture","key_prefix":"WPF"});
    let (status, reply) = case
        .http
        .command(&case.fixture, &case.root, "project_create", &args)
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let project = reply["data"]["id"].as_str().unwrap();
    let grants = web_grants(&case, &narrowed).await;
    let (_, generation, caps) = grants
        .iter()
        .find(|(id, _, _)| id == project)
        .expect("the new project is in the web scope");
    assert_eq!(caps, &BrowserCapability::ALL);
    assert_eq!(*generation, 1);
    let revoked_grant: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.project_grants WHERE issuer_id=$1 AND project_id=$2)",
    )
    .bind(&revoked.credentials.issuer_id)
    .bind(project)
    .fetch_one(&case.fixture.pool)
    .await
    .unwrap();
    assert!(!revoked_grant);
}
