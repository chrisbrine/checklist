use crate::fixtures::Fixture;
use crate::helpers::{browser_get, enroll_scoped, get_error, get_no_store_data, owner_web_get};
use crate::net::Http;
use crate::reader;
use crate::seed::{PROJ_ALPHA, PROJ_BETA, insert_open_ticket, insert_project, seed_projects_bulk};
use checklist_domain::identity::BROWSER_PROJECT_LIMIT;
use checklist_domain::identity::BrowserCapability::*;
use reqwest::StatusCode;

pub(crate) async fn run_per_slice_overview_gating() {
    let fixture = Fixture::new().await;
    insert_project(&fixture, PROJ_ALPHA, "Alpha", "AL", false).await;
    insert_project(&fixture, PROJ_BETA, "Beta", "BE", false).await;
    insert_open_ticket(
        &fixture,
        PROJ_ALPHA,
        "a-1",
        "AL-1",
        "blocked",
        "Alpha blocked",
    )
    .await;
    insert_open_ticket(
        &fixture,
        PROJ_BETA,
        "b-1",
        "BE-1",
        "blocked",
        "Beta blocked",
    )
    .await;

    let (http, _run) = Http::start(&fixture).await;
    assert_tickets_without_detail_slice(&http, &fixture).await;
    assert_mixed_detail_slice(&http, &fixture).await;
    assert_disjoint_summary(&http, &fixture).await;
}

async fn assert_tickets_without_detail_slice(http: &Http, fixture: &Fixture) {
    let no_detail = enroll_scoped(
        fixture,
        &[
            (PROJ_ALPHA, &[ProjectsRead, TicketsRead]),
            (PROJ_BETA, &[ProjectsRead, TicketsRead]),
        ],
    )
    .await;
    let combined = get_no_store_data(browser_get(
        http,
        &no_detail,
        "/v1/workspace/overview?surface=overview",
    ))
    .await;
    assert_eq!(combined["groups"]["project_counts"]["total"], "2");
    for detail_group in [
        "needs_active",
        "needs_quiet",
        "needs_recovery",
        "recent_reviews",
    ] {
        assert_eq!(
            combined["groups"][detail_group],
            serde_json::json!({"available": false})
        );
    }
    let (status, code) = get_error(browser_get(
        http,
        &no_detail,
        "/v1/workspace/overview?surface=needs_recovery",
    ))
    .await;
    assert_eq!(
        (status, code.as_str()),
        (StatusCode::FORBIDDEN, "CAPABILITY_FORBIDDEN")
    );
}

async fn assert_mixed_detail_slice(http: &Http, fixture: &Fixture) {
    let mixed = enroll_scoped(
        fixture,
        &[
            (PROJ_ALPHA, &[ProjectsRead, TicketsRead, TicketDetailRead]),
            (PROJ_BETA, &[ProjectsRead, TicketsRead]),
        ],
    )
    .await;
    let mixed_ov = get_no_store_data(browser_get(
        http,
        &mixed,
        "/v1/workspace/overview?surface=overview",
    ))
    .await;
    assert_eq!(mixed_ov["groups"]["project_counts"]["total"], "2");
    assert_eq!(mixed_ov["groups"]["needs_recovery"]["total"], "1");
    assert_eq!(
        mixed_ov["groups"]["needs_recovery"]["rows"][0]["project_id"],
        PROJ_ALPHA
    );

    let proj_only = enroll_scoped(fixture, &[(PROJ_ALPHA, &[ProjectsRead])]).await;
    let (status, code) = get_error(browser_get(
        http,
        &proj_only,
        "/v1/workspace/overview?surface=overview",
    ))
    .await;
    assert_eq!(
        (status, code.as_str()),
        (StatusCode::FORBIDDEN, "CAPABILITY_FORBIDDEN")
    );
}

pub(crate) async fn run_2048_project_cap() {
    let fixture = Fixture::new().await;
    let ids = seed_over_cap_projects(&fixture).await;
    let hot = ids[BROWSER_PROJECT_LIMIT - 8].as_str();
    for t in 0..5 {
        let tid = format!("hot-{t}");
        let key = format!("HT-{t}");
        insert_open_ticket(&fixture, hot, &tid, &key, "queued", "Hot").await;
    }

    let reader = reader::enroll_all(&fixture).await;
    let (http, _run) = Http::start(&fixture).await;
    assert_cap_totals_and_paging(&http, &fixture, &reader, hot).await;
}

async fn seed_over_cap_projects(fixture: &Fixture) -> Vec<String> {
    let existing: i64 =
        sqlx::query_scalar("SELECT count(*) FROM checklist.projects WHERE NOT archived")
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    let add_count = (BROWSER_PROJECT_LIMIT + 4).saturating_sub(existing as usize);
    let ids: Vec<String> = (0..add_count).map(|n| format!("cap-{n:04}")).collect();
    let names: Vec<String> = (0..add_count)
        .map(|n| format!("Cap Project {n:04}"))
        .collect();
    seed_projects_bulk(fixture, &ids, &names).await;
    ids
}

async fn assert_cap_totals_and_paging(
    http: &Http,
    fixture: &Fixture,
    reader: &reader::Reader,
    hot: &str,
) {
    let cap_str = BROWSER_PROJECT_LIMIT.to_string();
    for req in [
        owner_web_get(http, fixture, "/v1/workspace/overview?surface=overview"),
        browser_get(http, reader, "/v1/workspace/overview?surface=overview"),
    ] {
        let ov = get_no_store_data(req).await;
        assert_eq!(ov["groups"]["project_counts"]["total"], cap_str);
        assert_eq!(
            ov["groups"]["project_counts"]["rows"]
                .as_array()
                .unwrap()
                .len(),
            20
        );
        assert_eq!(ov["groups"]["project_counts"]["rows"][0]["project_id"], hot);
        assert_eq!(
            ov["groups"]["project_counts"]["rows"][0]["ticket_count"],
            "5"
        );
    }

    let page1 = get_no_store_data(browser_get(
        http,
        reader,
        "/v1/workspace/overview?surface=project_counts&limit=50",
    ))
    .await;
    assert_eq!(page1["total"], cap_str);
    assert_eq!(page1["rows"].as_array().unwrap().len(), 50);
    let next = page1["next_cursor"].as_str().unwrap();
    let page2 = get_no_store_data(browser_get(
        http,
        reader,
        &format!("/v1/workspace/overview?surface=project_counts&limit=50&cursor={next}"),
    ))
    .await;
    assert_eq!(page2["rows"].as_array().unwrap().len(), 50);
    assert!(page2["previous_cursor"].is_string());
    assert_ne!(
        page2["rows"][0]["project_id"],
        page1["rows"][0]["project_id"]
    );
}

async fn assert_disjoint_summary(http: &Http, fixture: &Fixture) {
    // Identical ticket IDs in two projects must never cross-match during hydration.
    insert_open_ticket(
        fixture,
        PROJ_BETA,
        "a-1",
        "BE-2",
        "queued",
        "Private Beta title",
    )
    .await;
    sqlx::query(
        "INSERT INTO checklist.human_requests
         (project_id,id,revision,task_id,requester_kind,requester_label,form_revision,blocking,state,created_at,form)
         VALUES ($1,'ask',1,'a-1','system','System',1,false,'open',now(),jsonb_build_object('title','Choice'))"
    ).bind(PROJ_BETA).execute(&fixture.pool).await.unwrap();
    let mixed = enroll_scoped(
        fixture,
        &[
            (PROJ_ALPHA, &[ProjectsRead, TicketsRead]),
            (PROJ_BETA, &[ProjectsRead, NeedsYouRead, TicketDetailRead]),
        ],
    )
    .await;
    let page = get_no_store_data(browser_get(http, &mixed, "/v1/workspace/overview/summary")).await;
    let results = &page["tickets_page"];
    assert_eq!(results["matched_count"], "1");
    assert_eq!(results["tasks"][0]["title"], "Alpha blocked");
    assert!(results["tasks"][0]["request_count"].is_null());
    assert_eq!(results["overview_request_count"], "1");
    assert_eq!(results["overview_requests"][0]["project_id"], PROJ_BETA);
    assert!(results["overview_requests"][0]["task_key"].is_null());
    assert!(!page.to_string().contains("Private Beta title"));
    let hidden = get_no_store_data(browser_get(
        http,
        &mixed,
        "/v1/workspace/overview/summary?text=Private",
    ))
    .await;
    assert_eq!(hidden["tickets_page"]["matched_count"], "0");
    assert_eq!(hidden["tickets_page"]["overview_request_count"], "0");
}
