//! Seed a ticket and claim it as an agent.

use super::case::Case;
use checklist_store_identity::Credentials;
use reqwest::StatusCode;
use serde_json::{Value, json};

pub async fn seed_ticket(case: &Case, project: &str, ticket: &str, status: &str) {
    let pool = &case.fixture.pool;
    sqlx::query("INSERT INTO checklist.project_work_fences VALUES ($1) ON CONFLICT DO NOTHING")
        .bind(project)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO checklist.epics(project_id,id,key,revision,name)
         VALUES($1,'fixture-epic','ID-E1',1,'Fixture') ON CONFLICT DO NOTHING",
    )
    .bind(project)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
         SELECT $1,name,1,name,name,position FROM unnest(ARRAY['queued','active','review','done']) WITH ORDINALITY s(name,position)
         ON CONFLICT DO NOTHING"
    ).bind(project).execute(pool).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness,kind,details)
         VALUES($1,$2,$2,1,'fixture-epic',$3,$2,'ready','question','{\"acceptance_revision\":1}')"
    ).bind(project).bind(ticket).bind(status).execute(pool).await.unwrap();
}

pub async fn claim(case: &Case, project: &str, agent: &Credentials, task: &str) -> Value {
    seed_ticket(case, project, task, "queued").await;
    let path = format!("/v1/queries/task_context?project_id={project}&task_id={task}");
    let (status, reply) = case.http.get(agent, &path).await;
    assert_eq!(status, StatusCode::OK, "{path}: {reply}");
    assert_eq!(reply["data"]["task"]["id"], task, "{reply}");
    let triage = case
        .http
        .call(
            &case.fixture,
            agent,
            "triage_orchestrate",
            json!({"project_id":project,"action":"start","name":task}),
        )
        .await;
    assert_eq!(triage["name"], task, "{triage}");
    assert_eq!(
        triage["orchestrator"]["session_id"], agent.issuer_id,
        "{triage}"
    );
    let claim = case
        .http
        .call(
            &case.fixture,
            agent,
            "work_claim",
            json!({"project_id":project,"task_id":task,"expected_revision":1}),
        )
        .await;
    assert_eq!(claim["task"]["status_category"], "active", "{claim}");
    claim
}
