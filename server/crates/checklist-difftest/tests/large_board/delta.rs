use super::*;

async fn seed_closed_only_board(pool: &PgPool) {
    let seed_sql = format!(
        "UPDATE checklist.tickets SET archived = true WHERE project_id = '{PROJECT}';
         INSERT INTO checklist.epics (project_id, id, revision, key, name)
         VALUES ('{PROJECT}', 'ep-delta', 1, 'ID-E9', 'Delta')
         ON CONFLICT DO NOTHING;
         INSERT INTO checklist.statuses (project_id, id, revision, name, category, sort_order)
         VALUES ('{PROJECT}', 'st-done', 1, 'Done', 'done', 90),
                ('{PROJECT}', 'st-act', 1, 'Active', 'active', 10)
         ON CONFLICT DO NOTHING;
         INSERT INTO checklist.tickets
            (project_id, id, revision, key, title, epic_id, status_id, readiness, sort_order, archived, trashed, purged)
         VALUES
            ('{PROJECT}', 'closed-1', 1, 'ID-201', 'Closed One', 'ep-delta', 'st-done', 'ready', 1, false, false, false),
            ('{PROJECT}', 'closed-2', 1, 'ID-202', 'Archived Two', 'ep-delta', 'st-act', 'ready', 2, true, false, false);"
    );
    sqlx::raw_sql(AssertSqlSafe(seed_sql))
        .execute(pool)
        .await
        .unwrap();
}

async fn verify_native_closed_delta_and_ids_cap(f: &Fixture) {
    let key = [9u8; 32];
    let grants = [(PROJECT.to_owned(), 1_i64)];
    let state = owner_read_state("cl695-delta-clamp", &key, &grants);
    let view = default_board_view();
    let mut tx = f.pool.begin().await.unwrap();
    let delta_args = json!({
        "view": view, "ids": ["closed-1", "closed-2"], "facets": "none", "http_summary": ""
    });
    let (delta, _) = ticket_page::page(&mut tx, Some(PROJECT), &delta_args, &state)
        .await
        .unwrap();
    let tp = &delta["tickets_page"];
    assert_eq!(task_ids(&delta).len(), 2);
    assert_eq!(tp["matched_count"].as_i64().unwrap(), 2);
    assert!(tp["scoped_count"].as_i64().unwrap() >= tp["matched_count"].as_i64().unwrap());
    assert!(delta.get("_http_ticket_etag").is_none());

    let too_many: Vec<String> = (0..51).map(|i| format!("t-{i}")).collect();
    for bad in [
        json!({"view": view, "ids": too_many, "facets": "none"}),
        json!({"view": view, "ids": ["bad\nid"], "facets": "none"}),
    ] {
        assert!(
            ticket_page::page(&mut tx, Some(PROJECT), &bad, &state)
                .await
                .is_err()
        );
    }
    tx.commit().await.unwrap();
}

#[checklist_test_pg::pg_test]
async fn delta_scoped_count_clamps_to_matched_and_enforces_ids_contract() {
    let f = Fixture::new().await;
    seed_closed_only_board(&f.pool).await;
    verify_native_closed_delta_and_ids_cap(&f).await;

    let reader = enroll_browser(&f).await;
    let (http, _running) = Http::start(&f).await;
    let proj = browser_selector::encode(PROJECT).unwrap();
    let filter = encode_secret(
        br#"{"view":{"surface":"tickets","status_filter":"all","tag_filter":"all","group_by":"status","order_by":"manual"}}"#,
    );
    let resp = body(http.browser_request(
        &http.gateway,
        Method::GET,
        &format!("/v1/projects/{proj}/tickets?ids=closed-1,closed-2&facets=none&filter={filter}"),
        &reader,
    ))
    .await;
    let counts = &resp["data"]["tickets_page"]["counts"];
    let scoped: i64 = counts["scoped"].as_str().unwrap().parse().unwrap();
    let matched: i64 = counts["matched"].as_str().unwrap().parse().unwrap();
    assert_eq!(matched, 2);
    assert!(scoped >= matched);
}
