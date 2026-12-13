//! CL-591: Checklist web sees every project the Mac app sees.

use super::*;
use crate::reader::{self, Reader};
use checklist_domain::identity::{BROWSER_PROJECT_LIMIT, BrowserCapability};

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

/// Create a project as the fixture's container root session; return its ID.
async fn create_project(case: &Case, name: &str, key_prefix: &str) -> String {
    let args = json!({"name":name,"key_prefix":key_prefix});
    let (status, reply) = case
        .http
        .command(&case.fixture, &case.root, "project_create", &args)
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    reply["data"]["id"].as_str().unwrap().to_owned()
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
    let project = &create_project(&case, "Web parity fixture", "WPF").await;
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

/// Beyond the web's live-project bound the reader keeps reading its newest 32
/// projects instead of being refused, and a new project is among them.
#[tokio::test]
async fn reader_beyond_the_web_bound_reads_its_newest_projects() {
    let case = Case::new("claude", false, false).await;
    sqlx::query(
        "INSERT INTO checklist.projects(id,revision,name,key_prefix,agent_rule_changes,
            policy_revision,taxonomy_revision,settings_revision,context_revision,closed_days,
            next_ticket_number,next_epic_number,next_triage_number,created_at)
         SELECT 'bound-'||g,1,'Bound '||g,'BND','allowed',1,1,1,1,30,1,1,1,now()-interval '1 day'
         FROM generate_series(1,40-(SELECT count(*) FROM checklist.projects)) g",
    )
    .execute(&case.fixture.pool)
    .await
    .unwrap();
    let reader = reader::enroll_all(&case.fixture).await;
    assert_eq!(
        web_grants(&case, &reader).await.len(),
        BROWSER_PROJECT_LIMIT
    );
    let project = &create_project(&case, "Beyond the web bound", "BWB").await;
    let grants = web_grants(&case, &reader).await;
    assert_eq!(grants.len(), BROWSER_PROJECT_LIMIT);
    assert!(
        grants
            .iter()
            .any(|(id, _, caps)| id == project && caps == &BrowserCapability::ALL)
    );
    let held: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.project_grants WHERE issuer_id=$1 AND revoked_at IS NULL",
    )
    .bind(&reader.credentials.issuer_id)
    .fetch_one(&case.fixture.pool)
    .await
    .unwrap();
    assert!(
        held > BROWSER_PROJECT_LIMIT as i64,
        "every project is granted; reads show the bound"
    );
}

/// A restored project joins a live reader that never held a grant for it.
#[tokio::test]
async fn restored_project_joins_live_readers() {
    let case = Case::new("claude", false, false).await;
    let reader = reader::enroll_all(&case.fixture).await;
    let project = create_project(&case, "Restored web project", "RWP").await;
    // Model a project from before CL-591: the reader never held a grant for it.
    sqlx::query("DELETE FROM checklist.project_grants WHERE project_id=$1 AND issuer_id=$2")
        .bind(&project)
        .bind(&reader.credentials.issuer_id)
        .execute(&case.fixture.pool)
        .await
        .unwrap();
    for (revision, archived) in [(1, true), (2, false)] {
        let args = json!({"project_id":project,"expected_revision":revision,"archived":archived});
        let (status, reply) = case
            .http
            .command(&case.fixture, &case.root, "project_archive", &args)
            .await;
        assert_eq!(status, StatusCode::OK, "{reply}");
    }
    let grants = web_grants(&case, &reader).await;
    assert!(
        grants
            .iter()
            .any(|(id, _, caps)| id == &project && caps == &BrowserCapability::ALL)
    );
}
