use super::{super::tickets, wire_filter};
use crate::{
    assembly::{Assembly, json_response},
    identity_fixture::{OTHER_PROJECT, PROJECT},
};
use reqwest::{StatusCode, header};
use serde_json::json;

pub(super) async fn global_owner_reads_and_cursors_follow_current_project_grants() {
    let server = Assembly::start().await;
    tickets::seed_project(&server).await;
    tickets::queued_ticket(&server, "Home ticket one").await;
    tickets::queued_ticket(&server, "Home ticket two").await;
    seed_foreign_owner_work(&server).await;

    let owner = &server.db.owner;
    let filter = wire_filter(
        &json!({"surface":"tickets","status_filter":"all","tag_filter":"all",
                                     "group_by":"none","order_by":"manual"}),
    );
    let global = "/v1/tickets";
    let (projects_headers, _) =
        json_response(server.get("/v1/projects", owner), StatusCode::OK).await;
    let (_, before) = json_response(
        server.get_query(
            global,
            owner,
            &[("filter", filter.as_str()), ("limit", "1")],
        ),
        StatusCode::OK,
    )
    .await;
    let before = &before["data"]["tickets_page"];
    assert_eq!(before["matched_count"], 3);
    assert_eq!(before["human_task_count"], 1);
    assert_eq!(before["outstanding_request_count"], 2);
    let old_cursor = before["next_cursor"].as_str().unwrap();

    let scoped_page = check_scoped_owner_work(&server, &filter).await;
    check_revoked_grant(
        &server,
        &filter,
        &projects_headers,
        &scoped_page,
        old_cursor,
    )
    .await;
}

async fn check_revoked_grant(
    server: &Assembly,
    filter: &str,
    projects_headers: &header::HeaderMap,
    scoped_page: &serde_json::Value,
    old_cursor: &str,
) {
    let owner = &server.db.owner;
    let global = "/v1/tickets";
    server.revoke(owner, Some(OTHER_PROJECT)).await;
    let (headers, listed) = json_response(
        server
            .get("/v1/projects", owner)
            .header(header::IF_NONE_MATCH, &projects_headers[header::ETAG]),
        StatusCode::OK,
    )
    .await;
    assert_ne!(headers[header::ETAG], projects_headers[header::ETAG]);
    let ids = listed["data"]["projects"].as_array().unwrap();
    assert_eq!(ids.len(), 1);
    assert_eq!(ids[0]["id"], PROJECT);
    let (_, after) = json_response(
        server.get_query(global, owner, &[("filter", filter)]),
        StatusCode::OK,
    )
    .await;
    let after = &after["data"]["tickets_page"];
    assert_eq!(after["matched_count"], 2);
    assert_eq!(after["human_task_count"], 0);
    assert_eq!(after["outstanding_request_count"], 1);
    assert_eq!(after["projects"], scoped_page["projects"]);
    let (_, reset) = json_response(
        server.get_query(
            global,
            owner,
            &[("filter", filter), ("limit", "1"), ("cursor", old_cursor)],
        ),
        StatusCode::CONFLICT,
    )
    .await;
    assert_eq!(reset["error"]["code"], "CURSOR_RESET");
}

async fn seed_foreign_owner_work(server: &Assembly) {
    sqlx::query(
        "INSERT INTO checklist.epics(project_id,id,key,revision,name)
        VALUES($1,'foreign-epic','FX-E1',1,'Foreign Epic')",
    )
    .bind(OTHER_PROJECT)
    .execute(&server.db.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
        VALUES($1,'queued',1,'Queued','queued',1)",
    )
    .bind(OTHER_PROJECT)
    .execute(&server.db.pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO checklist.tickets
        (project_id,id,key,revision,epic_id,status_id,title,readiness,kind,assigned_owner)
        VALUES($1,'foreign-owner-ticket','FX-1',1,'foreign-epic','queued','Foreign owner ticket','ready','question',true)")
        .bind(OTHER_PROJECT).execute(&server.db.pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.human_requests
        (id,project_id,task_id,revision,requester_kind,requester_label,form_revision,blocking,state,created_at,form)
        VALUES('foreign-owner-request',$1,'foreign-owner-ticket',1,'system','fixture',1,false,'pending',statement_timestamp(),'{}')")
        .bind(OTHER_PROJECT).execute(&server.db.pool).await.unwrap();
}

pub(super) async fn ticket_note_search_bounds_aggregation_and_preserves_note_order() {
    let server = Assembly::start().await;
    tickets::seed_project(&server).await;
    let ticket = tickets::queued_ticket(&server, "Bounded transcript").await;
    seed_note_transcript(&server, &ticket, 10_000, "note-").await;
    let filter = wire_filter(
        &json!({"surface":"tickets","status_filter":"all","tag_filter":"all",
                                  "group_by":"none","order_by":"manual"}),
    );
    let path = format!("/v1/projects/{PROJECT}/tickets?filter={filter}&text=boundary%20phrase");
    let owner = &server.db.owner;
    let (_, matched) = json_response(server.get(&path, owner), StatusCode::OK).await;
    assert_eq!(matched["data"]["tickets_page"]["matched_count"], 1);
    assert_eq!(matched["data"]["tickets_page"]["tasks"][0]["id"], ticket);

    seed_note_transcript(&server, &ticket, 1, "over-count-").await;
    let (_, refusal) = json_response(server.get(&path, owner), StatusCode::PAYLOAD_TOO_LARGE).await;
    assert_eq!(refusal["error"]["code"], "RESULT_TOO_LARGE");

    // Select a different ticket to exercise the byte limit below the row limit.
    let large = tickets::queued_ticket(&server, "Large notes").await;
    sqlx::query("INSERT INTO checklist.messages
        (id,project_id,task_id,revision,author,author_kind,origin,kind,effective_audience,body,created_at)
        SELECT 'large-'||ordinal,$1,$2,1,'synthetic','system','system','note','all',
               repeat('a',65536),statement_timestamp() FROM generate_series(1,256) ordinal")
        .bind(PROJECT).bind(&large).execute(&server.db.pool).await.unwrap();
    let keys = json!([large]).to_string();
    let (_, refusal) = json_response(
        server.get_query(
            &format!("/v1/projects/{PROJECT}/tickets"),
            owner,
            &[
                ("filter", filter.as_str()),
                ("text", "boundary phrase"),
                ("keys", keys.as_str()),
            ],
        ),
        StatusCode::PAYLOAD_TOO_LARGE,
    )
    .await;
    assert_eq!(refusal["error"]["code"], "RESULT_TOO_LARGE");
}

async fn seed_note_transcript(server: &Assembly, ticket: &str, count: i64, prefix: &str) {
    let pool = &server.db.pool;
    // Keep the fixture insert below the PostgreSQL gate's transaction budget.
    for first in (1..=count).step_by(500) {
        let last = (first + 499).min(count);
        sqlx::query("INSERT INTO checklist.messages
        (id,project_id,task_id,revision,author,author_kind,origin,kind,effective_audience,body,created_at)
        SELECT $3||ordinal,$1,$2,1,'synthetic','system','system','note','all',
            CASE ordinal WHEN 1 THEN 'boundary' WHEN 2 THEN 'phrase' ELSE 'tail' END,
            statement_timestamp() FROM generate_series($4::bigint,$5::bigint) ordinal ORDER BY ordinal")
            .bind(PROJECT).bind(ticket).bind(prefix).bind(first).bind(last).execute(pool).await.unwrap();
    }
}

async fn check_scoped_owner_work(server: &Assembly, filter: &str) -> serde_json::Value {
    let scoped = format!("/v1/projects/{PROJECT}/tickets");
    let (_, page) = json_response(
        server.get_query(&scoped, &server.db.owner, &[("filter", filter)]),
        StatusCode::OK,
    )
    .await;
    let scoped_page = &page["data"]["tickets_page"];
    assert_eq!(scoped_page["projects"].as_array().unwrap().len(), 1);
    assert_eq!(scoped_page["outstanding_request_count"], 1);
    assert_eq!(scoped_page["human_task_count"], 0);

    scoped_page.clone()
}
