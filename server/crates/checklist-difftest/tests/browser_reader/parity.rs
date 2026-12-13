//! CL-591: the web reader has no 32-project cap.

use super::fixtures::{Fixture, PROJECT};
use super::reader;
use checklist_domain::identity::BrowserCapability;
use checklist_store_identity::browser::BrowserGrantChange;

#[tokio::test]
async fn operator_scope_change_grants_more_than_32_projects() {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    let reader = reader::enroll(&f).await;
    let ids: Vec<String> = (0..40).map(|n| format!("parity-project-{n:02}")).collect();
    for id in &ids {
        seed_project(&f, id).await;
    }
    let mut scope = reader.set_scope(1);
    scope.projects = ids
        .iter()
        .map(|id| BrowserGrantChange {
            project_id: id.clone(),
            capabilities: BrowserCapability::ALL.to_vec(),
            expected_generation: None,
        })
        .collect();
    f.service
        .set_browser_reader_scope(&f.operator, scope)
        .await
        .unwrap();
    let granted: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.project_grants WHERE issuer_id=$1 AND revoked_at IS NULL",
    )
    .bind(&reader.credentials.issuer_id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(
        granted,
        ids.len() as i64 + 1,
        "the 40 new projects plus {PROJECT}"
    );
}

async fn seed_project(f: &Fixture, id: &str) {
    for sql in [
        "INSERT INTO checklist.projects
         (id,revision,name,key_prefix,agent_rule_changes,policy_revision,taxonomy_revision,settings_revision,
          context_revision,closed_days,next_ticket_number,next_epic_number,next_triage_number)
         VALUES ($1,1,$1,'PP','owner_only',1,1,1,1,30,1,1,1)",
        "INSERT INTO checklist.project_work_fences VALUES ($1)",
        "INSERT INTO checklist.project_removal_fences (project_id) VALUES ($1)",
    ] {
        sqlx::query(sql).bind(id).execute(&f.pool).await.unwrap();
    }
}
