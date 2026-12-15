use super::*;

async fn list(case: &Case, mut args: Value) -> Value {
    args["project_id"] = json!(PROJECT);
    args["fields"] = json!(["key"]);
    case.http
        .mcp(&case.root, "task_list", &args, json!({}))
        .await
}

fn keys(page: &Value) -> Vec<String> {
    let tasks = page["tasks"].as_array().unwrap_or_else(|| panic!("{page}"));
    tasks
        .iter()
        .map(|task| task["key"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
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
        let page = list(&case, json!({"text":text,"limit":1})).await;
        assert_eq!(page["total"], 0, "{page}");
    }
    for text in ["markerword", "30%_", "test MarkerWord", "CAFÉ 30%_"] {
        let page = list(&case, json!({"text":text,"limit":1})).await;
        assert_eq!(page["total"], 1, "{page}");
        assert_eq!(page["tasks"][0]["key"], "literal");
        assert_eq!(page["has_more"], false);
    }
}

#[tokio::test]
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

#[tokio::test]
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

const FILLER: &str = "A fairly typical ticket brief \u{2013} with no hit \u{d7} here. ";

async fn seed_typographic_board(case: &Case) {
    for project in [PROJECT, OTHER_PROJECT] {
        work::seed_ticket(case, project, "typographic", "queued").await;
    }
    sqlx::query("UPDATE checklist.tickets SET title=$1, brief=$2 WHERE id='typographic'")
        .bind("Pass 30 \u{b7} Find the right project")
        .bind("Don\u{2019}t lose the en\u{2013}dash \u{fb01}le; keep a\u{a0}b and one two three four five six seven eight nine ten.")
        .execute(&case.fixture.pool).await.unwrap();
    // 200 briefs of about 4 KB, each with typographic characters throughout.
    sqlx::query(
        "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,brief,readiness,kind,details)
         SELECT $1,'other-'||i,'FX-'||i,1,'fixture-epic',CASE WHEN i%4=0 THEN 'done' ELSE 'queued' END,
            '30xx test',repeat($2,80),'ready','question','{}'
         FROM generate_series(1,200) i",
    ).bind(PROJECT).bind(FILLER).execute(&case.fixture.pool).await.unwrap();
}

#[tokio::test]
async fn worker_search_on_typographic_board_is_exact_scoped_and_paged() {
    let case = Case::new("codex", true, false).await;
    seed_typographic_board(&case).await;
    for (text, total) in [
        ("pass 30 \u{b7} find", 1),
        ("DON\u{2019}T", 1),
        ("en\u{2013}dash", 1),
        ("FILE", 1),
        ("a b and one", 1),
        ("one two three four five six seven eight nine ten", 1),
        ("\u{d7} here. A fairly", 200),
        ("zzqx \u{2013} nomatch", 0),
        ("lose the en\u{2014}dash", 0),
    ] {
        let page = list(&case, json!({"text":text,"limit":50})).await;
        assert_eq!(page["total"], total, "{text}: {page}");
    }
    let exact = list(&case, json!({"keys":["fx-7"]})).await;
    assert_eq!(keys(&exact), ["FX-7"]);
    let substring = list(&case, json!({"text":"FX-7"})).await;
    assert_eq!(substring["total"], 11, "FX-7 and FX-70..79: {substring}");
    let both = json!({"keys":["FX-4","FX-5"],"text":"\u{d7} here","status_ids":["done"]});
    assert_eq!(keys(&list(&case, both).await), ["FX-4"]);
    pages_cover_matches_and_reset_on_changed_scope(&case).await;
}

async fn pages_cover_matches_and_reset_on_changed_scope(case: &Case) {
    let query = json!({"text":"\u{d7} here","limit":30});
    let whole = list(case, json!({"text":"\u{d7} here","limit":200})).await;
    let mut seen = Vec::new();
    let mut next = list(case, query.clone()).await;
    let first_cursor = next["next_cursor"].as_str().unwrap().to_owned();
    loop {
        assert_eq!(next["total"], 200, "{next}");
        seen.extend(keys(&next));
        let Some(cursor) = next["next_cursor"].as_str() else {
            break;
        };
        let mut args = query.clone();
        args["cursor"] = json!(cursor);
        next = list(case, args).await;
    }
    assert_eq!(seen, keys(&whole));
    let unique: std::collections::BTreeSet<_> = seen.iter().collect();
    assert_eq!(unique.len(), 200);
    for mut changed in [
        json!({"text":"\u{d7} her","limit":30}),
        json!({"text":"\u{d7} here","limit":31}),
        json!({"text":"\u{d7} here","limit":30,"status_ids":["done"]}),
        json!({"text":"\u{d7} here","limit":30,"archived":true}),
    ] {
        changed["cursor"] = json!(first_cursor);
        let reset = list(case, changed).await;
        assert_eq!(reset["error"]["code"], "CURSOR_RESET", "{reset}");
    }
}
