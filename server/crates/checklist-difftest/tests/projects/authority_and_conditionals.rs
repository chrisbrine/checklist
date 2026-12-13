use super::*;

pub(crate) async fn authority_and_conditionals() {
    let server = Server::start().await;
    let primary = server
        .invoke(
            "project_create",
            &json!({"name":"Scope fixture","key_prefix":"SC"}),
        )
        .await;
    let foreign = server
        .invoke(
            "project_create",
            &json!({"name":"Foreign fixture","key_prefix":"FO"}),
        )
        .await;
    let p = primary["data"]["id"].as_str().unwrap();
    let other = foreign["data"]["id"].as_str().unwrap();
    let epic = server
        .invoke("epic_create", &json!({"project_id":p,"name":"First epic"}))
        .await;
    let other_epic = server
        .invoke(
            "epic_create",
            &json!({"project_id":other,"name":"Second epic"}),
        )
        .await;
    let ticket = server
        .invoke(
            "task_create",
            &json!({"project_id":p,"epic_id":epic["data"]["id"],"title":"First ticket"}),
        )
        .await;
    let other_ticket = server
        .invoke(
            "task_create",
            &json!({"project_id":other,"epic_id":other_epic["data"]["id"],"title":"Second ticket"}),
        )
        .await;
    let ticket = ticket["data"]["id"].as_str().unwrap();
    let other_ticket = other_ticket["data"]["id"].as_str().unwrap();
    assert_project_validators(&server, p, ticket, other, other_ticket).await;
    assert_worker_read_scope(&server, p, other).await;
    assert_active_context_edit(&server, p, ticket).await;
    assert_worker_cannot_create_project(&server).await;
    assert_owner_only_status_rules(&server, p).await;
}

async fn assert_project_validators(
    server: &Server,
    p: &str,
    ticket: &str,
    other: &str,
    other_ticket: &str,
) {
    let read = server.read("task_get", &json!({"project_id":p,"task_id":ticket}));
    let read_foreign = server.read(
        "task_get",
        &json!({"project_id":other,"task_id":other_ticket}),
    );
    let read_foreign = read_foreign.send().await.unwrap();
    let foreign_tag = read_foreign
        .headers()
        .get("etag")
        .unwrap()
        .to_str()
        .unwrap();
    let current_read = read.send().await.unwrap();
    let tag = current_read
        .headers()
        .get("etag")
        .unwrap()
        .to_str()
        .unwrap();
    let patch = json!({"title":"Refined ticket"});
    let cross = server
        .invoke(
            "task_edit",
            &json!({"project_id":p,"task_id":ticket,
        "expected_revision":1,"if_match":foreign_tag,"patch":patch}),
        )
        .await;
    assert_eq!(cross["error"]["code"], "REVISION_CONFLICT");
    let applied = server
        .invoke(
            "task_edit",
            &json!({"project_id":p,"task_id":ticket,
        "expected_revision":1,"if_match":tag,"patch":patch}),
        )
        .await;
    assert_eq!(applied["data"]["revision"], 2, "{applied}");
    let same_revision = server
        .read("task_get", &json!({"project_id":p,"task_id":ticket}))
        .header("if-none-match", tag)
        .send()
        .await
        .unwrap();
    assert_eq!(same_revision.status(), StatusCode::OK);
    assert_ne!(same_revision.headers().get("etag").unwrap(), tag);
}

async fn assert_worker_read_scope(server: &Server, p: &str, other: &str) {
    server.enroll_worker(p).await;
    let worker = server.worker.get().unwrap();
    let worker_read = server
        .read_as("project_list", &json!({}), &worker.access_token)
        .send()
        .await
        .unwrap();
    let worker_read: Value = serde_json::from_slice(&worker_read.bytes().await.unwrap()).unwrap();
    assert_eq!(worker_read["data"]["projects"].as_array().unwrap().len(), 1);
    let named = server
        .read_as("task_list", &json!({"project_id":p}), &worker.access_token)
        .send()
        .await
        .unwrap();
    assert_eq!(named.status(), StatusCode::OK);
    let refused = server
        .read_as(
            "task_list",
            &json!({"project_id":other}),
            &worker.access_token,
        )
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
}

async fn assert_active_context_edit(server: &Server, p: &str, ticket: &str) {
    let status = server
        .worker_call(
            "status_create",
            &json!({"project_id":p,"name":"Agent parked","category":"parked"}),
        )
        .await;
    assert_eq!(status["data"]["name"], "Agent parked", "{status}");
    seed_current_attempt(server, p, ticket).await;
    let before = event_head(server).await;
    let context = json!({"project_id":p,"expected_revision":2,"brief":"New owner context"});
    let attempted = server.invoke("project_edit", &context).await;
    assert_eq!(attempted["error"]["code"], "CONTEXT_CHANGE_UNAVAILABLE");
    assert_eq!(attempted["error"]["details"], json!({"field":"brief"}));
    assert_eq!(event_head(server).await, before);
    let updated = server
        .worker_call(
            "project_edit",
            &json!({"project_id":p,"expected_revision":2,
        "brief":"New worker brief", "pinned_decisions":["Agent context"],
        "policy":{"allowed_providers":["codex"],"required_gates":["review"]},
        "reason":"Exercise the same policy checks as policy_apply"}),
        )
        .await;
    assert_worker_context(&updated);
}

fn assert_worker_context(updated: &Value) {
    let data = &updated["data"];
    assert_eq!(data["revision"], 3, "{updated}");
    assert_eq!(data["brief"], "New worker brief");
    assert_eq!(data["context_revision"], 2);
    assert_eq!(data["pinned_decisions"][0]["origin"], "agent");
    assert_eq!(data["pinned_decisions"][0]["body"], "Agent context");
    assert_eq!(data["policy"]["allowed_providers"], json!(["codex"]));
    assert_eq!(data["policy_revision"], 2);
    assert!(data["previous_context_revision_id"].is_string());
}

async fn seed_current_attempt(server: &Server, p: &str, ticket: &str) {
    sqlx::query(
        "INSERT INTO checklist.attempts(project_id,id,revision,task_id,phase,state)
        VALUES($1,'active-for-context',1,$2,'implement','active')",
    )
    .bind(p)
    .bind(ticket)
    .execute(&server.fixture.pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE checklist.tickets SET active_attempt_id='active-for-context',
        status_id=(SELECT id FROM checklist.statuses WHERE project_id=$1 AND category='active')
        WHERE project_id=$1 AND id=$2",
    )
    .bind(p)
    .bind(ticket)
    .execute(&server.fixture.pool)
    .await
    .unwrap();
}

async fn assert_worker_cannot_create_project(server: &Server) {
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.projects")
        .fetch_one(&server.fixture.pool)
        .await
        .unwrap();
    let grants: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.project_grants")
        .fetch_one(&server.fixture.pool)
        .await
        .unwrap();
    let refused = server
        .worker_call("project_create", &json!({"name":"Forbidden project"}))
        .await;
    assert_eq!(refused["error"]["code"], "FORBIDDEN");
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM checklist.projects")
            .fetch_one(&server.fixture.pool)
            .await
            .unwrap(),
        count
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM checklist.project_grants")
            .fetch_one(&server.fixture.pool)
            .await
            .unwrap(),
        grants
    );
}

async fn assert_owner_only_status_rules(server: &Server, p: &str) {
    let switch = server
        .invoke(
            "project_settings_save",
            &json!({
                "project_id":p,"expected_revision":3,"policy":{"agent_rule_changes":"owner_only"}
            }),
        )
        .await;
    assert_eq!(
        switch["data"]["policy"]["agent_rule_changes"], "owner_only",
        "{switch}"
    );
    let refused = server
        .worker_call(
            "status_create",
            &json!({"project_id":p,"name":"Refused status","category":"parked"}),
        )
        .await;
    assert_eq!(
        refused["error"]["code"], "HUMAN_CHANNEL_REQUIRED",
        "{refused}"
    );
}
