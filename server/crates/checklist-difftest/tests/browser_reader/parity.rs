//! CL-591: the web's live-project bound, and pairing that races project creation.

use super::fixtures::Fixture;
use super::reader;
use checklist_domain::identity::{BROWSER_PROJECT_LIMIT, BrowserCapability};
use checklist_store_core::Error;
use checklist_store_identity::browser::BrowserGrantChange;
use sqlx::PgConnection;
use std::time::{Duration, Instant};

async fn seed_project(db: &mut PgConnection, id: &str) {
    for sql in [
        "INSERT INTO checklist.projects
         (id,revision,name,key_prefix,agent_rule_changes,policy_revision,taxonomy_revision,settings_revision,
          context_revision,closed_days,next_ticket_number,next_epic_number,next_triage_number)
         VALUES ($1,1,$1,'PP','owner_only',1,1,1,1,30,1,1,1)",
        "INSERT INTO checklist.project_work_fences VALUES ($1)",
        "INSERT INTO checklist.project_removal_fences (project_id) VALUES ($1)",
    ] {
        sqlx::query(sql).bind(id).execute(&mut *db).await.unwrap();
    }
}

fn grants(ids: &[String]) -> Vec<BrowserGrantChange> {
    ids.iter()
        .map(|id| BrowserGrantChange {
            project_id: id.clone(),
            capabilities: BrowserCapability::ALL.to_vec(),
            expected_generation: None,
        })
        .collect()
}

/// One operator request names at most 32 projects, but a reader may hold more:
/// the web reads its newest 32 instead of refusing the reader.
#[tokio::test]
async fn reader_with_more_live_grants_than_the_bound_still_reads() {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    let reader = reader::enroll(&f).await;
    let ids: Vec<String> = (0..=BROWSER_PROJECT_LIMIT)
        .map(|n| format!("bound-project-{n:02}"))
        .collect();
    for id in &ids {
        seed_project(&mut f.pool.acquire().await.unwrap(), id).await;
    }
    let mut scope = reader.set_scope(1);
    scope.projects = grants(&ids);
    let refused = f.service.set_browser_reader_scope(&f.operator, scope).await;
    assert!(
        matches!(refused, Err(Error::InvalidInput)),
        "33 projects in one request"
    );
    let mut scope = reader.set_scope(1);
    scope.projects = grants(&ids[1..]);
    f.service
        .set_browser_reader_scope(&f.operator, scope)
        .await
        .unwrap();
    let (_tx, read) = f
        .service
        .browser_snapshot(&reader.credentials.access_token, reader.peer())
        .await
        .unwrap();
    assert_eq!(
        read.grants().len(),
        BROWSER_PROJECT_LIMIT,
        "33 live grants, 32 read"
    );
}

/// Pairing takes the project creation lock, so it waits for a creation in
/// flight and then grants that project too.
#[tokio::test]
async fn pairing_waits_for_a_concurrent_project_creation() {
    let f = Fixture::new().await;
    let mut creation = f.pool.begin().await.unwrap();
    sqlx::query("SELECT checklist.lock_container_project_grants()")
        .execute(&mut *creation)
        .await
        .unwrap();
    seed_project(&mut creation, "racing-project").await;
    let commit_later = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        creation.commit().await.unwrap();
        Instant::now()
    };
    let pair = async { (reader::enroll_all(&f).await, Instant::now()) };
    let (committed_at, (reader, paired_at)) = tokio::join!(commit_later, pair);
    assert!(
        paired_at >= committed_at,
        "pairing finished while the creation held the lock"
    );
    let granted: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.project_grants WHERE issuer_id=$1 AND project_id='racing-project')",
    )
    .bind(&reader.credentials.issuer_id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert!(granted);
}
