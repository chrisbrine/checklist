use crate::fixtures::Fixture;
use crate::helpers::{
    browser_get, enroll_scoped, get_error, get_json_with_etag, get_no_store_data, owner_web_get,
    p1, revoke_project_grant,
};
use crate::net::Http;
use crate::reader::Reader;
use crate::seed::{PROJ_ALPHA, PROJ_ARCHIVED, PROJ_BETA, PROJ_HIDDEN, seed_parity_fixture};
use checklist_domain::identity::BrowserCapability::*;
use checklist_store_runtime::projects::Read;
use reqwest::StatusCode;
use serde_json::{Value, json};

pub(crate) async fn run_parity_fixture() {
    let fixture = Fixture::new().await;
    fixture.store.prepare_event_window().await.unwrap();
    seed_parity_fixture(&fixture).await;
    let all_caps = [ProjectsRead, TicketsRead, TicketDetailRead, NeedsYouRead];
    let reader = enroll_scoped(
        &fixture,
        &[
            (PROJ_ALPHA, &all_caps),
            (PROJ_BETA, &all_caps),
            (PROJ_ARCHIVED, &all_caps),
        ],
    )
    .await;
    let (http, _run) = Http::start(&fixture).await;

    // Grant while active, then archive. A previously visible grant must stop contributing.
    sqlx::query("UPDATE checklist.projects SET archived=true WHERE id=$1")
        .bind(PROJ_ARCHIVED)
        .execute(&fixture.pool)
        .await
        .unwrap();
    assert_parity_overview_and_requests(&http, &fixture, &reader).await;
    assert_parity_search_and_revocation(&http, &fixture, &reader).await;
}

async fn assert_parity_overview_and_requests(http: &Http, fixture: &Fixture, reader: &Reader) {
    let ov = get_no_store_data(browser_get(
        http,
        reader,
        "/v1/workspace/overview?surface=overview",
    ))
    .await;
    let pc = &ov["groups"]["project_counts"];
    assert_eq!(pc["total"], "2");
    assert_eq!(pc["rows"][0]["project_id"], PROJ_ALPHA);
    assert_eq!(pc["rows"][0]["ticket_count"], "7");
    assert_eq!(pc["rows"][1]["project_id"], PROJ_BETA);
    assert_eq!(pc["rows"][1]["ticket_count"], "0");
    assert!(!ov.to_string().contains(PROJ_HIDDEN));
    assert!(!ov.to_string().contains(PROJ_ARCHIVED));

    assert_browser_summary(http, reader).await;
    assert_owner_summary(http, fixture).await;
}

async fn assert_browser_summary(http: &Http, reader: &Reader) {
    let summary =
        get_no_store_data(browser_get(http, reader, "/v1/workspace/overview/summary")).await;
    let page = &summary["tickets_page"];
    assert_eq!(page["tickets_available"], true);
    assert_eq!(page["requests_available"], true);
    assert_eq!(page["overview_request_count"], "4");
    assert_eq!(page["overview_snoozed_count"], "1");
    assert_eq!(page["overview_actionable_count"], "3");
    assert_eq!(page["overview_requests"].as_array().unwrap().len(), 3);
    assert_eq!(page["matched_count"], "7");
    assert!(!summary.to_string().contains("req-backup"));
    let scope = json!({"allowed_projects":[PROJ_ALPHA,PROJ_BETA]}).to_string();
    let body = json!({"data": &summary}).to_string();
    assert!(checklist_web_core::decode_workspace_summary(&body, &scope).is_ok());
}

async fn assert_owner_summary(http: &Http, fixture: &Fixture) {
    let owner_sum = get_no_store_data(owner_web_get(
        http,
        fixture,
        &format!(
            "/v1/workspace/overview/summary?project_id={}",
            p1(PROJ_ALPHA)
        ),
    ))
    .await;
    assert_eq!(owner_sum["tickets_page"]["overview_request_count"], "5");
    assert_eq!(owner_sum["tickets_page"]["overview_snoozed_count"], "1");
    assert_eq!(owner_sum["tickets_page"]["overview_actionable_count"], "4");
    compare_native_summary(fixture, &owner_sum["tickets_page"]).await;
}

async fn compare_native_summary(fixture: &Fixture, shared: &Value) {
    let query = json!({"view": {"surface": "overview", "status_filter": "all", "tag_filter": "all",
                               "group_by": "status", "order_by": "manual"}});
    let native = fixture
        .service
        .read_project_resource(
            &fixture.owner.access_token,
            Read::Tickets(Some(PROJ_ALPHA)),
            &query,
        )
        .await
        .unwrap();
    let page = &native.data["tickets_page"];
    for field in ["matched_count", "overview_request_count"] {
        assert_eq!(page[field].to_string(), shared[field], "{field}");
    }
    let ids = |rows: &Value| {
        rows.as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].clone())
            .collect::<Vec<_>>()
    };
    for field in ["tasks", "overview_requests"] {
        assert_eq!(ids(&page[field]), ids(&shared[field]), "{field}");
    }
}

async fn assert_parity_search_and_revocation(http: &Http, fixture: &Fixture, reader: &Reader) {
    let (inbox, _) =
        get_json_with_etag(browser_get(http, reader, "/v1/workspace?surface=requests")).await;
    assert_eq!(inbox["open_count"], "3");

    let searched = get_no_store_data(browser_get(
        http,
        reader,
        "/v1/workspace/overview/summary?text=NeedleMatch",
    ))
    .await;
    let sp = &searched["tickets_page"];
    assert_eq!(sp["matched_count"], "1");
    assert_eq!(sp["tasks"][0]["id"], "a-3");
    assert_eq!(sp["overview_request_count"], "1");
    assert_eq!(sp["overview_snoozed_count"], "0");

    let (badge, _) =
        get_json_with_etag(browser_get(http, reader, "/v1/workspace?surface=requests")).await;
    assert_eq!(badge["open_count"], "3");
    verify_revoked_access(http, fixture, reader).await;
}

async fn verify_revoked_access(http: &Http, fixture: &Fixture, reader: &Reader) {
    let before = get_no_store_data(browser_get(
        http,
        reader,
        "/v1/workspace/overview/summary?limit=1",
    ))
    .await;
    let cursor = before["tickets_page"]["next_cursor"].as_str().unwrap();
    revoke_project_grant(fixture, reader, PROJ_ALPHA, 1).await;
    let (_, code) = get_error(browser_get(
        http,
        reader,
        &format!("/v1/workspace/overview/summary?limit=1&cursor={cursor}"),
    ))
    .await;
    assert_eq!(code, "CURSOR_RESET");
    let after_ov = get_no_store_data(browser_get(
        http,
        reader,
        "/v1/workspace/overview?surface=overview",
    ))
    .await;
    assert_eq!(after_ov["groups"]["project_counts"]["total"], "1");
    assert!(!after_ov.to_string().contains(PROJ_ALPHA));
    let after =
        get_no_store_data(browser_get(http, reader, "/v1/workspace/overview/summary")).await;
    assert_eq!(after["tickets_page"]["overview_request_count"], "0");
    assert_eq!(after["tickets_page"]["matched_count"], "0");
    assert!(!after.to_string().contains(PROJ_ALPHA));
    let (status, _) = get_error(browser_get(
        http,
        reader,
        &format!(
            "/v1/workspace/overview?surface=overview&project_id={}",
            p1(PROJ_ALPHA)
        ),
    ))
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

pub(crate) async fn run_search_and_isolation() {
    let fixture = Fixture::new().await;
    seed_parity_fixture(&fixture).await;
    seed_notes_and_triage(&fixture).await;
    let (http, _run) = Http::start(&fixture).await;

    verify_ticket_note_search_gating(&http, &fixture).await;
    verify_request_only_and_denied_readers(&http, &fixture).await;

    let with_detail = enroll_scoped(
        &fixture,
        &[(PROJ_ALPHA, &[ProjectsRead, TicketsRead, TicketDetailRead])],
    )
    .await;
    verify_detail_search(&http, &with_detail).await;
    verify_summary_paging(&http, &with_detail).await;
}

async fn seed_notes_and_triage(fixture: &Fixture) {
    sqlx::query(
        "INSERT INTO checklist.messages
         (project_id, id, revision, task_id, author, author_kind, origin, kind,
          effective_audience, body, created_at)
         VALUES
         ($1, 'msg-visible', 1, 'a-1', 'owner', 'owner', 'human_ui', 'note',
          'all', 'VisibleNoteNeedle', now()),
         ($1, 'msg-private', 1, 'a-1', 'system', 'system', 'system', 'note',
          'holder', 'PrivateAgentNeedle', now())",
    )
    .bind(PROJ_ALPHA)
    .execute(&fixture.pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO checklist.triages (project_id, id, key, revision, name)
         VALUES ($1, 'tr-1', 'AL-T1', 1, 'Triage One')",
    )
    .bind(PROJ_ALPHA)
    .execute(&fixture.pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO checklist.triage_memberships
         (project_id, id, revision, triage_id, task_id, joined_at)
         VALUES ($1, 'tm-1', 1, 'tr-1', 'a-1', now())",
    )
    .bind(PROJ_ALPHA)
    .execute(&fixture.pool)
    .await
    .unwrap();
}

async fn verify_ticket_note_search_gating(http: &Http, fixture: &Fixture) {
    let tickets_only = enroll_scoped(fixture, &[(PROJ_ALPHA, &[ProjectsRead, TicketsRead])]).await;
    let sum_t = get_no_store_data(browser_get(
        http,
        &tickets_only,
        "/v1/workspace/overview/summary?text=VisibleNoteNeedle",
    ))
    .await;
    assert_eq!(sum_t["tickets_page"]["tickets_available"], true);
    assert_eq!(sum_t["tickets_page"]["requests_available"], false);
    assert_eq!(sum_t["tickets_page"]["matched_count"], "0");
    assert!(
        sum_t["tickets_page"]
            .get("overview_snoozed_count")
            .is_none()
    );

    verify_ticket_only_decoder(http, &tickets_only).await;
    let brief = get_no_store_data(browser_get(
        http,
        &tickets_only,
        "/v1/workspace/overview/summary?text=HiddenBriefNeedle",
    ))
    .await;
    assert_eq!(brief["tickets_page"]["matched_count"], "0");
}

async fn verify_ticket_only_decoder(http: &Http, reader: &Reader) {
    let data = get_no_store_data(browser_get(http, reader, "/v1/workspace/overview/summary")).await;
    let scope = json!({"project_id": PROJ_ALPHA}).to_string();
    let mut body = json!({"data": data});
    assert!(checklist_web_core::decode_workspace_summary(&body.to_string(), &scope).is_ok());
    body["data"]["tickets_page"]["tasks"][0]["request_count"] = json!("1");
    assert!(checklist_web_core::decode_workspace_summary(&body.to_string(), &scope).is_err());
}

async fn verify_detail_search(http: &Http, with_detail: &Reader) {
    let vis = get_no_store_data(browser_get(
        http,
        with_detail,
        "/v1/workspace/overview/summary?text=VisibleNoteNeedle",
    ))
    .await;
    assert_eq!(vis["tickets_page"]["matched_count"], "1");
    assert_eq!(vis["tickets_page"]["tasks"][0]["id"], "a-1");

    let brief = get_no_store_data(browser_get(
        http,
        with_detail,
        "/v1/workspace/overview/summary?text=HiddenBriefNeedle",
    ))
    .await;
    assert_eq!(brief["tickets_page"]["matched_count"], "1");
    assert_eq!(brief["tickets_page"]["tasks"][0]["id"], "a-2");
    assert!(brief["tickets_page"]["tasks"][0]["request_count"].is_null());
    let priv_res = get_no_store_data(browser_get(
        http,
        with_detail,
        "/v1/workspace/overview/summary?text=PrivateAgentNeedle",
    ))
    .await;
    assert_eq!(priv_res["tickets_page"]["matched_count"], "0");
}

async fn verify_request_only_and_denied_readers(http: &Http, fixture: &Fixture) {
    let req_only = enroll_scoped(fixture, &[(PROJ_ALPHA, &[ProjectsRead, NeedsYouRead])]).await;
    let sum_r = get_no_store_data(browser_get(
        http,
        &req_only,
        "/v1/workspace/overview/summary",
    ))
    .await;
    assert_eq!(sum_r["tickets_page"]["tickets_available"], false);
    assert_eq!(sum_r["tickets_page"]["requests_available"], true);
    assert_eq!(sum_r["tickets_page"]["overview_request_count"], "4");
    assert!(
        sum_r["tickets_page"]["overview_requests"][0]
            .get("task_key")
            .is_none()
    );

    let key_probe = get_no_store_data(browser_get(
        http,
        &req_only,
        "/v1/workspace/overview/summary?text=AL-1",
    ))
    .await;
    assert_eq!(key_probe["tickets_page"]["overview_request_count"], "0");

    let proj_only = enroll_scoped(fixture, &[(PROJ_ALPHA, &[ProjectsRead])]).await;
    let (status, code) = get_error(browser_get(
        http,
        &proj_only,
        "/v1/workspace/overview/summary",
    ))
    .await;
    assert_eq!(
        (status, code.as_str()),
        (StatusCode::FORBIDDEN, "CAPABILITY_FORBIDDEN")
    );
}

async fn verify_summary_paging(http: &Http, reader: &Reader) {
    let p1_res = get_no_store_data(browser_get(
        http,
        reader,
        "/v1/workspace/overview/summary?limit=3",
    ))
    .await;
    let page1 = &p1_res["tickets_page"];
    assert_eq!(page1["matched_count"], "7");
    assert_eq!(page1["tasks"].as_array().unwrap().len(), 3);
    assert_eq!(page1["has_more"], true);
    assert!(page1["previous_cursor"].is_null());
    let next1 = page1["next_cursor"].as_str().unwrap();

    let p2_res = get_no_store_data(browser_get(
        http,
        reader,
        &format!("/v1/workspace/overview/summary?limit=3&cursor={next1}"),
    ))
    .await;
    let page2 = &p2_res["tickets_page"];
    assert_eq!(page2["tasks"].as_array().unwrap().len(), 3);
    assert_ne!(page2["tasks"][0]["id"], page1["tasks"][0]["id"]);
    let prev2 = page2["previous_cursor"].as_str().unwrap();

    let back_res = get_no_store_data(browser_get(
        http,
        reader,
        &format!("/v1/workspace/overview/summary?limit=3&cursor={prev2}"),
    ))
    .await;
    assert_eq!(
        back_res["tickets_page"]["tasks"][0]["id"],
        page1["tasks"][0]["id"]
    );
    assert!(back_res["tickets_page"]["previous_cursor"].is_null());

    let (status, code) = get_error(browser_get(
        http,
        reader,
        &format!("/v1/workspace/overview/summary?limit=3&text=NeedleMatch&cursor={next1}"),
    ))
    .await;
    assert_eq!(
        (status, code.as_str()),
        (StatusCode::CONFLICT, "CURSOR_RESET")
    );
}
