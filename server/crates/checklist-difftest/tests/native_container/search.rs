use super::*;

async fn search(case: &Case, text: &str) -> Value {
    let args = json!({"project_id":PROJECT,"text":text,"fields":["key"],"limit":1});
    case.http
        .mcp(&case.root, "task_list", &args, json!({}))
        .await
}

#[checklist_test_pg::pg_test]
async fn worker_search_large_briefs_keep_scope_and_literal_matches() {
    let case = Case::new("codex", true, false).await;
    for project in [PROJECT, OTHER_PROJECT] {
        work::seed_ticket(&case, project, "literal", "queued").await;
    }
    sqlx::query("UPDATE checklist.tickets SET title='CAFÉ 30%_ test', brief='MarkerWord' WHERE id='literal'")
        .execute(&case.fixture.pool).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,brief,readiness,kind,details)
         SELECT $1,'other-'||i,'FX-'||i,1,'fixture-epic','queued','30xx test',
            repeat('A fairly typical ticket brief with no hit. ',90) ||
            CASE WHEN i%2=0 THEN ' café' ELSE '' END,'ready','question','{}'
         FROM generate_series(1,200) i",
    ).bind(PROJECT).execute(&case.fixture.pool).await.unwrap();
    for text in ["marker word", "zéphyr"] {
        let page = search(&case, text).await;
        assert_eq!(page["total"], 0, "{page}");
    }
    for text in ["markerword", "30%_", "test MarkerWord", "CAFÉ 30%_"] {
        let page = search(&case, text).await;
        assert_eq!(page["total"], 1, "{page}");
        assert_eq!(page["tasks"][0]["key"], "literal");
        assert_eq!(page["has_more"], false);
    }
}

#[checklist_test_pg::pg_test]
async fn receipt_read_reports_store_timeout_then_recovers() {
    let case = Case::new("codex", false, false).await;
    let args = json!({"project_id":PROJECT,"action":"start","name":"Test receipt"});
    let (status, reply) = case
        .http
        .command(&case.fixture, &case.root, "triage_orchestrate", &args)
        .await;
    assert_eq!(status, StatusCode::OK);
    let id = reply["command_id"].as_str().unwrap();
    let path = format!("/v1/commands/{id}?project_id={PROJECT}");
    let mut fence = case.fixture.pool.begin().await.unwrap();
    sqlx::query("SELECT epoch FROM checklist.store_removal_fence FOR UPDATE")
        .execute(&mut *fence)
        .await
        .unwrap();
    let (status, unavailable) = case.http.get(&case.root, &path).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(unavailable["error"]["code"], "STORE_UNAVAILABLE");
    assert!(unavailable.get("data").is_none());
    fence.rollback().await.unwrap();
    let (status, receipt) = case.http.get(&case.root, &path).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(receipt["command_id"], id);
    assert_eq!(receipt["command_outcome"], "succeeded");
}

#[checklist_test_pg::pg_test]
async fn source_attempt_lookup_by_key_returns_the_scoped_internal_id() {
    let case = Case::new("codex", true, false).await;
    let project = PROJECT;
    let ticket = Uuid::new_v4().to_string();
    let claim = work::claim(&case, project, &case.root, &ticket).await;
    work::seed_ticket(&case, OTHER_PROJECT, "different", "queued").await;
    sqlx::query("UPDATE checklist.tickets SET key='FX-972' WHERE id=$1 OR id='different'")
        .bind(&ticket)
        .execute(&case.fixture.pool)
        .await
        .unwrap();
    for selector in ["FX-972", ticket.as_str()] {
        let path = format!("/v1/projects/{project}/tickets/{selector}?source_attempt=true");
        let (status, reply) = case.http.get(&case.root, &path).await;
        assert_eq!(status, StatusCode::OK);
        let data = &reply["data"];
        assert_eq!(data["id"], ticket);
        assert_eq!(data["key"], "FX-972");
        assert_eq!(data["project_id"], project);
        assert_eq!(data["source_attempt"]["id"], claim["id"]);
    }
}
