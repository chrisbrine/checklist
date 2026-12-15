use super::Server;
use serde_json::{Value, json};

pub(super) struct Seeded {
    pub server: Server,
    pub project: String,
    pub epics: Vec<String>,
    pub tasks: Vec<String>,
    pub triages: Vec<String>,
}

pub(super) async fn seed_project() -> Seeded {
    let server = Server::start().await;
    let created = server
        .invoke(
            "project_create",
            &json!({"name":"Batch Hydration","key_prefix":"BH"}),
        )
        .await;
    let project = created["data"]["id"].as_str().unwrap().to_owned();
    let taxonomy = server
        .invoke("taxonomy_get", &json!({"project_id": project}))
        .await;
    let statuses = taxonomy["data"]["statuses"].as_array().unwrap();
    let active = status_id(statuses, "active");
    let done = status_id(statuses, "done");
    let tags = seed_tags(&server, &project).await;
    let epics = seed_epics(&server, &project, 8).await;
    let tasks = seed_tasks(&server, &project, &epics, &tags, (&active, &done)).await;
    let triages = seed_triages(&server, &project, &tasks).await;
    Seeded {
        server,
        project,
        epics,
        tasks,
        triages,
    }
}

fn status_id(statuses: &[Value], category: &str) -> String {
    statuses
        .iter()
        .find(|row| row["category"] == category)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn seed_tags(server: &Server, project: &str) -> Vec<String> {
    let mut ids = Vec::new();
    for (name, color) in [("Perf", "blue"), ("SQL", "green"), ("Batch", "orange")] {
        let created = server
            .invoke(
                "tag_create",
                &json!({"project_id": project, "name": name, "color": color}),
            )
            .await;
        ids.push(created["data"]["id"].as_str().unwrap().to_owned());
    }
    ids
}

async fn seed_epics(server: &Server, project: &str, count: usize) -> Vec<String> {
    let mut ids = Vec::new();
    for i in 0..count {
        let created = server
            .invoke(
                "epic_create",
                &json!({"project_id": project, "name": format!("Epic {i}")}),
            )
            .await;
        ids.push(created["data"]["id"].as_str().unwrap().to_owned());
    }
    ids
}

async fn seed_tasks(
    server: &Server,
    project: &str,
    epics: &[String],
    tags: &[String],
    (active, done): (&str, &str),
) -> Vec<String> {
    let mut ids = Vec::new();
    for i in 0..12 {
        let epic = &epics[i % (epics.len() - 1)];
        let tag_ids = if i % 3 == 0 {
            json!([tags[0], tags[1]])
        } else {
            json!([tags[i % tags.len()]])
        };
        let created = server
            .invoke(
                "task_create",
                &json!({
                    "project_id": project, "title": format!("Task {i}"),
                    "brief": format!("Brief for task {i}"), "epic_id": epic,
                    "readiness": "ready", "priority": if i % 2 == 0 { "high" } else { "normal" },
                    "tag_ids": tag_ids,
                }),
            )
            .await;
        ids.push(created["data"]["id"].as_str().unwrap().to_owned());
    }
    link_and_transition(server, project, &ids, active, done).await;
    ids
}

async fn link_and_transition(
    server: &Server,
    project: &str,
    tasks: &[String],
    active: &str,
    done: &str,
) {
    for (task, prereq, required) in [
        (&tasks[1], &tasks[0], true),
        (&tasks[2], &tasks[0], false),
        (&tasks[3], &tasks[4], true),
    ] {
        let reply = server
            .invoke(
                "task_link",
                &json!({
                    "project_id": project, "task_id": task, "expected_revision": 1,
                    "target_task_id": prereq, "relation": "depends_on", "required": required
                }),
            )
            .await;
        assert!(reply.get("data").is_some(), "task_link failed: {reply}");
    }
    sqlx::query("UPDATE checklist.tickets SET readiness='ready' WHERE project_id=$1 AND id=$2")
        .bind(project)
        .bind(&tasks[3])
        .execute(&server.fixture.pool)
        .await
        .unwrap();
    transition_task(server, project, &tasks[5], "block", "Waiting on upstream").await;
    for (task, status) in [(&tasks[0], done), (&tasks[6], active)] {
        sqlx::query("UPDATE checklist.tickets SET status_id=$3 WHERE project_id=$1 AND id=$2")
            .bind(project)
            .bind(task)
            .bind(status)
            .execute(&server.fixture.pool)
            .await
            .unwrap();
    }
    sqlx::query(
        "UPDATE checklist.tickets SET details = details || jsonb_build_object('duplicate_of_task_id', $3::text)
         WHERE project_id=$1 AND id=$2",
    )
    .bind(project)
    .bind(&tasks[11])
    .bind(&tasks[0])
    .execute(&server.fixture.pool)
    .await
    .unwrap();
}

async fn transition_task(server: &Server, project: &str, task: &str, action: &str, reason: &str) {
    let row = server
        .invoke("task_get", &json!({"project_id": project, "task_id": task}))
        .await;
    let rev = row["data"]["revision"].as_i64().unwrap();
    let reply = server
        .invoke(
            "task_transition",
            &json!({"project_id": project, "task_id": task, "expected_revision": rev, "action": action, "reason": reason}),
        )
        .await;
    assert!(reply.get("data").is_some(), "transition failed: {reply}");
}

async fn seed_triages(server: &Server, project: &str, tasks: &[String]) -> Vec<String> {
    let mut ids = Vec::new();
    for i in 0..6 {
        let tid = format!("00000000-0000-4000-8000-0000000001{i:02}");
        sqlx::query(
            "INSERT INTO checklist.triages(project_id,id,key,revision,name,archived,created_at,updated_at,details)
             VALUES($1,$2,$3,1,$4,$5,statement_timestamp(),statement_timestamp(),$6)",
        )
        .bind(project)
        .bind(&tid)
        .bind(format!("BH-T{}", i + 1))
        .bind(format!("Triage {i}"))
        .bind(i == 5)
        .bind(json!({"purpose": format!("Purpose {i}")}))
        .execute(&server.fixture.pool)
        .await
        .unwrap();
        ids.push(tid);
    }
    for (idx, (triage_idx, task_idx, exited)) in [
        (0, 0, false),
        (0, 1, false),
        (1, 2, false),
        (1, 5, false),
        (2, 6, false),
        (2, 7, true),
        (3, 8, false),
    ]
    .into_iter()
    .enumerate()
    {
        sqlx::query(
            "INSERT INTO checklist.triage_memberships(project_id,id,revision,triage_id,task_id,actor,joined_at,exited_at,exit_id,exit_reason,details)
             VALUES($1,$2,1,$3,$4,'owner',statement_timestamp(),CASE WHEN $5 THEN statement_timestamp() END,
                    CASE WHEN $5 THEN 'exit-1' END,CASE WHEN $5 THEN 'manual' END,'{}'::jsonb)",
        )
        .bind(project)
        .bind(format!("00000000-0000-4000-8000-0000000002{idx:02}"))
        .bind(&ids[triage_idx])
        .bind(&tasks[task_idx])
        .bind(exited)
        .execute(&server.fixture.pool)
        .await
        .unwrap();
    }
    ids
}
