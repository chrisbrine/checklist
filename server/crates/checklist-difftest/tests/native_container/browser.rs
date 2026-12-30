//! CL-591: Checklist web sees every project the Mac app sees.

use super::*;
use crate::reader::{self, Reader};
use checklist_domain::identity::{BROWSER_PROJECT_LIMIT, BrowserCapability};

/// Active project IDs visible to the Desktop owner via `owner_web_snapshot`.
async fn owner_active_ids(case: &Case) -> Vec<String> {
    let (_tx, read) = case
        .fixture
        .service
        .owner_web_snapshot(&case.fixture.owner.access_token)
        .await
        .unwrap();
    read.grants()
        .iter()
        .filter(|grant| !grant.project_archived)
        .map(|grant| grant.project_id.clone())
        .collect()
}

/// Assert Web (`browser_snapshot`) and Desktop (`owner_web_snapshot`) show the
/// exact same active projects, with zero `browser_reader` rows in `project_grants`.
async fn assert_owner_web_parity(case: &Case, reader: &Reader) -> Vec<String> {
    let (_tx, web) = case
        .fixture
        .service
        .browser_snapshot(&reader.credentials.access_token, reader.peer())
        .await
        .unwrap();
    let web_ids: Vec<String> = web
        .grants()
        .iter()
        .filter(|grant| !grant.project_archived)
        .map(|grant| grant.project_id.clone())
        .collect();
    assert_eq!(web_ids, owner_active_ids(case).await);
    let rows: i64 =
        sqlx::query_scalar("SELECT count(*) FROM checklist.project_grants WHERE issuer_id=$1")
            .bind(&reader.credentials.issuer_id)
            .fetch_one(&case.fixture.pool)
            .await
            .unwrap();
    assert_eq!(rows, 0, "browser_reader must hold zero project_grants rows");
    web_ids
}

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
#[checklist_test_pg::pg_test]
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
#[checklist_test_pg::pg_test]
async fn created_project_joins_live_readers_but_not_revoked_ones() {
    let case = Case::new("claude", false, false).await;
    let narrowed = reader::enroll(&case.fixture).await;
    let revoked = reader::enroll_all(&case.fixture).await;
    case.fixture
        .service
        .revoke_browser_reader(&case.fixture.operator, revoked.revoke())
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
    let active_ids = assert_owner_web_parity(&case, &narrowed).await;
    assert!(active_ids.iter().any(|id| id == project));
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

/// Seed old projects until the store holds `total` of them.
async fn seed_old_projects(case: &Case, total: usize) {
    sqlx::query(
        "INSERT INTO checklist.projects(id,revision,name,key_prefix,agent_rule_changes,
            policy_revision,taxonomy_revision,settings_revision,context_revision,closed_days,
            next_ticket_number,next_epic_number,next_triage_number,created_at)
         SELECT 'bound-'||g,1,'Bound '||g,'BND','allowed',1,1,1,1,30,1,1,1,now()-interval '1 day'
         FROM generate_series(1,$1-(SELECT count(*) FROM checklist.projects)) g",
    )
    .bind(total as i64)
    .execute(&case.fixture.pool)
    .await
    .unwrap();
}

/// CL-592: a reader with more than 32 projects reads all of them, and a new
/// project's automatic grant (CL-591) joins them, up to the new bound.
#[checklist_test_pg::pg_test]
async fn automatic_grants_reach_a_reader_with_more_than_32_projects() {
    let case = Case::new("claude", false, false).await;
    seed_old_projects(&case, 40).await;
    let reader = reader::enroll_all(&case.fixture).await;
    assert_eq!(web_grants(&case, &reader).await.len(), 40);
    let project = &create_project(&case, "Forty-first web project", "FFW").await;
    let grants = web_grants(&case, &reader).await;
    assert_eq!(grants.len(), 41);
    assert!(
        grants
            .iter()
            .any(|(id, _, caps)| id == project && caps == &BrowserCapability::ALL)
    );
}

/// Beyond the web's live-project bound (2,048) the reader keeps reading its
/// newest projects instead of being refused, and the newest is among them.
/// Agents create at most 1,024 projects (CL-585), so the store is seeded.
#[checklist_test_pg::pg_test]
async fn reader_beyond_the_web_bound_reads_its_newest_projects() {
    let case = Case::new("claude", false, false).await;
    seed_old_projects(&case, BROWSER_PROJECT_LIMIT + 8).await;
    sqlx::query(
        "INSERT INTO checklist.projects(id,revision,name,key_prefix,agent_rule_changes,
            policy_revision,taxonomy_revision,settings_revision,context_revision,closed_days,
            next_ticket_number,next_epic_number,next_triage_number,created_at)
         VALUES ('beyond-newest',1,'Beyond the web bound','BWB','allowed',1,1,1,1,30,1,1,1,now())",
    )
    .execute(&case.fixture.pool)
    .await
    .unwrap();
    let reader = reader::enroll_all(&case.fixture).await;
    let grants = web_grants(&case, &reader).await;
    assert_eq!(grants.len(), BROWSER_PROJECT_LIMIT);
    assert!(
        grants
            .iter()
            .any(|(id, _, caps)| id == "beyond-newest" && caps == &BrowserCapability::ALL)
    );
    let held: i64 =
        sqlx::query_scalar("SELECT count(*) FROM checklist.project_grants WHERE issuer_id=$1")
            .bind(&reader.credentials.issuer_id)
            .fetch_one(&case.fixture.pool)
            .await
            .unwrap();
    assert_eq!(
        held, 0,
        "browser_reader derives scope directly from checklist.projects without project_grants rows"
    );
    let live_projects: i64 =
        sqlx::query_scalar("SELECT count(*) FROM checklist.projects WHERE NOT archived")
            .fetch_one(&case.fixture.pool)
            .await
            .unwrap();
    assert!(
        live_projects > BROWSER_PROJECT_LIMIT as i64,
        "every live project is visible; reads show the bound"
    );
}

/// A restored project joins a live reader that never held a grant for it.
#[checklist_test_pg::pg_test]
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
        let active_ids = assert_owner_web_parity(&case, &reader).await;
        assert_eq!(active_ids.iter().any(|id| id == &project), !archived);
    }
    let grants = web_grants(&case, &reader).await;
    assert!(
        grants
            .iter()
            .any(|(id, _, caps)| id == &project && caps == &BrowserCapability::ALL)
    );
}
