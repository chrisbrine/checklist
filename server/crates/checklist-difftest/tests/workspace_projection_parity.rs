//! Owner Activity and Overview through the real workspace router and an isolated store.

#[path = "identity/fixtures.rs"]
pub mod identity_fixture;

use axum::{Json, response::IntoResponse};
use checklist_api_identity::owner_workspace as owner_inbox;
use checklist_api_registry::registry::{Access, deployment_routes};
use checklist_domain::identity::Permission;
use checklist_store_events::{EventDraft, finish_transaction};
use checklist_store_runtime::owner_inbox::WorkspaceCursorKey;
use checklist_store_runtime::projects::Read;
use identity_fixture::{Fixture, OTHER_PROJECT, OWNER_ID, PROJECT};
use reqwest::{Client, StatusCode, Url};
use serde_json::{Value, json};
use uuid::Uuid;

#[test]
fn owner_projections_use_existing_deployment_routes() {
    let routes = deployment_routes().unwrap();
    for path in ["/v1/workspace", "/v1/projects/{project_id}/epics"] {
        assert!(routes.iter().any(|route| {
            route.method == "GET" && route.path == path && route.access == Access::Client
        }));
    }
}

#[tokio::test]
async fn owner_epic_catalog_filters_before_paging_and_fences_progress_changes() {
    let fixture = Fixture::new().await;
    sqlx::raw_sql(include_str!("workspace_projection_parity/epics.sql"))
        .execute(&fixture.pool)
        .await
        .unwrap();
    let active = json!({"text":"match","archived":false,"limit":1});
    let first = epics(&fixture, PROJECT, &active).await.unwrap();
    let row = &first["groups"][0];
    assert_eq!(row["id"], "active-1");
    assert_eq!(row["ticket_count"], 2);
    assert_eq!(row["completed_count"], 1);
    assert!(row.get("members").is_none() && row.get("brief").is_none());
    let archived = epics(&fixture, PROJECT, &json!({"text":"match","archived":true}))
        .await
        .unwrap();
    assert_eq!(archived["groups"][0]["id"], "archived-epic");
    let exact = epics(&fixture, PROJECT, &json!({"epic_id":"active-1"}))
        .await
        .unwrap();
    assert_eq!(exact["groups"][0]["brief"], "Exact brief");
    assert_eq!(exact["groups"][0]["members"].as_array().unwrap().len(), 2);
    check_epic_fences(&fixture, active, first["next_cursor"].clone()).await;
}

async fn check_epic_fences(fixture: &Fixture, mut query: Value, cursor: Value) {
    query["cursor"] = cursor;
    let second = epics(fixture, PROJECT, &query).await.unwrap();
    assert_eq!(second["groups"][0]["id"], "active-2");
    assert_eq!(second["groups"][0]["name"].as_str().unwrap().len(), 200);
    assert_eq!(second["groups"][0]["key"].as_str().unwrap().len(), 128);
    for (key, value) in [
        ("text", json!("Different text")),
        ("archived", json!(true)),
        ("limit", json!(2)),
    ] {
        let mut changed = query.clone();
        changed[key] = value;
        check_epic_error(fixture, PROJECT, &changed, "CURSOR_RESET").await;
    }
    check_epic_error(fixture, OTHER_PROJECT, &query, "CURSOR_RESET").await;
    sqlx::query(
        "UPDATE checklist.tickets SET status_id='done' WHERE project_id=$1 AND id='active-ticket'",
    )
    .bind(PROJECT)
    .execute(&fixture.pool)
    .await
    .unwrap();
    check_epic_error(fixture, PROJECT, &query, "CURSOR_RESET").await;
    sqlx::query("UPDATE checklist.project_grants SET revoked_at=clock_timestamp() WHERE project_id=$1 AND issuer_id=$2")
        .bind(PROJECT).bind(OWNER_ID).execute(&fixture.pool).await.unwrap();
    check_epic_error(
        fixture,
        PROJECT,
        &json!({"projection":"summary"}),
        "FORBIDDEN",
    )
    .await;
}

async fn check_epic_error(fixture: &Fixture, project: &str, args: &Value, expected: &str) {
    let result = epics(fixture, project, args).await;
    assert!(matches!(result,
        Err(checklist_store_runtime::projects::ReadError::Auth(error)) if error.code()==expected));
}

async fn epics(
    fixture: &Fixture,
    project: &str,
    args: &Value,
) -> Result<Value, checklist_store_runtime::projects::ReadError> {
    fixture
        .service
        .read_project_resource(&fixture.owner.access_token, Read::Epics(project), args)
        .await
        .map(|view| view.data)
}

#[tokio::test]
async fn owner_overview_groups_use_exact_scope_eligibility_and_completion_cutoff() {
    let fixture = Fixture::new().await;
    sqlx::raw_sql(include_str!("workspace_projection_parity/overview.sql"))
        .execute(&fixture.pool)
        .await
        .unwrap();
    let (client, url, server) = serve(&fixture).await;
    let read = Reader {
        client,
        url,
        bearer: &fixture.owner.access_token,
    };
    let params = [
        ("surface", "overview"),
        ("project_id", PROJECT),
        ("since", "2026-12-01T00:00:00Z"),
    ];
    let data = data(read.fetch(params).await).await;
    assert_eq!(
        data["groups"]["project_counts"]["rows"][0]["ticket_count"],
        5
    );
    assert_eq!(data["groups"]["needs_pickup"]["total"], 2);
    assert_eq!(
        data["groups"]["needs_review"]["rows"][0]["id"],
        "review-ticket"
    );
    assert_eq!(data["groups"]["recent_reviews"]["total"], 3);
    assert_eq!(
        data["groups"]["recent_reviews"]["rows"][0]["id"],
        "review-4"
    );
    assert_eq!(
        data["groups"]["completed_since"]["rows"][0]["id"],
        "done-ticket"
    );
    assert_eq!(
        data["groups"]["completed_since"]["rows"][1]["id"],
        "imported-done"
    );
    check_overview_pages(&fixture, &read).await;
    check_project_counts(&fixture, &read).await;
    sqlx::query("UPDATE checklist.project_grants SET revoked_at=clock_timestamp() WHERE project_id=$1 AND issuer_id=$2")
        .bind(OTHER_PROJECT).bind(OWNER_ID).execute(&fixture.pool).await.unwrap();
    let foreign = read
        .fetch([("surface", "overview"), ("project_id", OTHER_PROJECT)])
        .await;
    assert_eq!(foreign.status(), StatusCode::FORBIDDEN);
    server.abort();
}

async fn check_project_counts(fixture: &Fixture, read: &Reader<'_>) {
    let query = [("surface", "project_counts"), ("limit", "1")];
    let first = data(read.fetch(query).await).await;
    assert_eq!(first["total"], 2);
    let cursor = first["next_cursor"].as_str().unwrap();
    let next = [query[0], query[1], ("cursor", cursor)];
    let second = data(read.fetch(next).await).await;
    assert_eq!(second["rows"][0]["project_id"], OTHER_PROJECT);
    assert_eq!(second["rows"][0]["ticket_count"], 1);
    sqlx::query(
        "UPDATE checklist.tickets SET archived=true WHERE project_id=$1 AND id='pickup-old'",
    )
    .bind(PROJECT)
    .execute(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(read.fetch(next).await.status(), StatusCode::CONFLICT);
}

async fn check_overview_pages(fixture: &Fixture, read: &Reader<'_>) {
    let first = data(
        read.fetch([("surface", "needs_pickup"), ("limit", "1")])
            .await,
    )
    .await;
    assert_eq!(first["total"], 3);
    let next = first["next_cursor"].as_str().unwrap();
    let mismatched = read
        .fetch([
            ("surface", "recent_reviews"),
            ("limit", "1"),
            ("cursor", next),
        ])
        .await;
    assert_eq!(mismatched.status(), StatusCode::CONFLICT);
    let next_query = [
        ("surface", "needs_pickup"),
        ("limit", "1"),
        ("cursor", next),
    ];
    let second = data(read.fetch(next_query).await).await;
    assert_ne!(second["rows"][0]["id"], first["rows"][0]["id"]);
    assert!(second["previous_cursor"].is_string());
    sqlx::query("UPDATE checklist.tickets SET title='Changed fixture row' WHERE project_id=$1 AND id='pickup-new'")
        .bind(PROJECT).execute(&fixture.pool).await.unwrap();
    assert_eq!(read.fetch(next_query).await.status(), StatusCode::CONFLICT);
}

#[tokio::test]
async fn owner_admission_reads_only_original_device_receipts_and_live_queues() {
    let fixture = Fixture::new().await;
    sqlx::raw_sql(include_str!("workspace_projection_parity/admission.sql"))
        .execute(&fixture.pool)
        .await
        .unwrap();
    let (client, url, server) = serve(&fixture).await;
    let read = Reader {
        client,
        url,
        bearer: &fixture.owner.access_token,
    };
    let query = [("surface", "admission"), ("project_id", PROJECT)];
    let scoped = data(read.fetch(query).await).await;
    assert_eq!(scoped["write_admission"], "writable");
    assert_eq!(scoped["pending_count"], 1);
    assert_eq!(
        scoped["pending"][0]["command_id"],
        "5ccbcdb8-6ff4-4549-927d-8febad0af345"
    );
    assert_eq!(
        scoped["last_change"]["command_id"],
        "5ccbcdb8-6ff4-4549-927d-8febad0af344"
    );
    check_admission_fences(&fixture, &read).await;
    server.abort();
}

async fn check_admission_fences(fixture: &Fixture, read: &Reader<'_>) {
    let global = [("surface", "admission")];
    assert_eq!(data(read.fetch(global).await).await["pending_count"], 2);
    let (_, machine) = fixture.machine(Permission::Read).await;
    let machine = Reader {
        client: read.client.clone(),
        url: read.url.clone(),
        bearer: &machine.access_token,
    };
    assert_eq!(machine.fetch(global).await.status(), StatusCode::FORBIDDEN);
    sqlx::query("UPDATE checklist.project_grants SET revoked_at=statement_timestamp() WHERE project_id=$1 AND issuer_id=$2")
        .bind(OTHER_PROJECT).bind(OWNER_ID).execute(&fixture.pool).await.unwrap();
    let foreign = read.fetch([global[0], ("project_id", OTHER_PROJECT)]).await;
    assert_eq!(foreign.status(), StatusCode::FORBIDDEN);
    sqlx::query("UPDATE checklist.installation SET admission_mode='read_only'")
        .execute(&fixture.pool)
        .await
        .unwrap();
    let current = data(read.fetch(global).await).await;
    assert_eq!(current["write_admission"], "read_only");
    assert_eq!(current["pending_count"], 1);
}

#[tokio::test]
async fn owner_request_search_matches_scoped_text_before_pagination() {
    let fixture = Fixture::new().await;
    sqlx::raw_sql(include_str!(
        "workspace_projection_parity/request_search.sql"
    ))
    .execute(&fixture.pool)
    .await
    .unwrap();
    let (client, url, server) = serve(&fixture).await;
    let read = Reader {
        client,
        url,
        bearer: &fixture.owner.access_token,
    };
    let query = [
        ("surface", "requests"),
        ("text", "straße"),
        ("project_id", PROJECT),
        ("limit", "1"),
    ];
    let first = data(read.fetch(query).await).await;
    let inbox = &first["owner_inbox"];
    assert_eq!(inbox["total"], 2);
    assert_eq!(inbox["rows"][0]["id"], "b-title");
    let cursor = ("cursor", inbox["next_cursor"].as_str().unwrap());
    let next = [query[0], query[1], query[2], query[3], cursor];
    let second = data(read.fetch(next).await).await;
    assert_eq!(second["owner_inbox"]["rows"][0]["id"], "c-message");
    let answered = data(
        read.fetch([
            query[0],
            query[1],
            query[2],
            ("owner_inbox_status", "answered"),
        ])
        .await,
    )
    .await;
    assert_eq!(answered["owner_inbox"]["rows"][0]["id"], "d-response");
    assert_eq!(answered["owner_inbox"]["actionable_count"], 0);
    check_request_search_fences(&fixture, &read, next).await;
    server.abort();
}

async fn check_request_search_fences(
    fixture: &Fixture,
    read: &Reader<'_>,
    next: [(&str, &str); 5],
) {
    let changed = [next[0], ("text", "Unmatched"), next[2], next[3], next[4]];
    assert_eq!(read.fetch(changed).await.status(), StatusCode::CONFLICT);
    sqlx::query("UPDATE checklist.messages SET body='Changed message' WHERE project_id=$1 AND id='visible-message'")
        .bind(PROJECT).execute(&fixture.pool).await.unwrap();
    assert_eq!(read.fetch(next).await.status(), StatusCode::CONFLICT);
    sqlx::query("UPDATE checklist.project_grants SET revoked_at=statement_timestamp() WHERE project_id=$1 AND issuer_id=$2")
        .bind(OTHER_PROJECT).bind(OWNER_ID).execute(&fixture.pool).await.unwrap();
    let foreign = read
        .fetch([next[0], next[1], ("project_id", OTHER_PROJECT)])
        .await;
    assert_eq!(foreign.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn owner_overview_work_groups_distinguish_progress_waits_and_fenced_handlers() {
    let fixture = Fixture::new().await;
    sqlx::raw_sql(include_str!("workspace_projection_parity/work_health.sql"))
        .execute(&fixture.pool)
        .await
        .unwrap();
    let (client, url, server) = serve(&fixture).await;
    let read = Reader {
        client,
        url,
        bearer: &fixture.owner.access_token,
    };
    let selected = data(
        read.fetch([("surface", "overview"), ("project_id", PROJECT)])
            .await,
    )
    .await;
    let groups = &selected["groups"];
    assert_eq!(groups["needs_active"]["total"], 4);
    let active = groups["needs_active"]["rows"].as_array().unwrap();
    let owner = active.iter().find(|row| row["id"] == "owner-work").unwrap();
    assert_eq!(owner["active_work"]["session_state"], "owner");
    assert_eq!(groups["needs_quiet"]["total"], 1);
    assert_eq!(groups["needs_quiet"]["rows"][0]["id"], "stale");
    assert_eq!(groups["needs_recovery"]["total"], 3);
    let recovered = groups["needs_recovery"]["rows"].as_array().unwrap();
    for (ticket, state) in [("ended", "ended"), ("fenced", "unknown")] {
        let row = recovered.iter().find(|row| row["id"] == ticket).unwrap();
        assert_eq!(row["active_work"]["session_state"], state);
    }
    check_work_group_fences(&fixture, &read).await;
    server.abort();
}

async fn check_work_group_fences(fixture: &Fixture, read: &Reader<'_>) {
    let query = [("surface", "needs_active"), ("limit", "1")];
    let page = data(read.fetch(query).await).await;
    assert_eq!(page["total"], 5);
    let cursor = ("cursor", page["next_cursor"].as_str().unwrap());
    let foreign = read
        .fetch([query[0], query[1], cursor, ("project_id", OTHER_PROJECT)])
        .await;
    assert_eq!(foreign.status(), StatusCode::CONFLICT);
    sqlx::query("UPDATE checklist.project_grants SET revoked_at=statement_timestamp() WHERE project_id=$1 AND issuer_id='health-worker'")
        .bind(PROJECT).execute(&fixture.pool).await.unwrap();
    assert_eq!(
        read.fetch([query[0], query[1], cursor]).await.status(),
        StatusCode::CONFLICT
    );
}

#[tokio::test]
async fn owner_activity_pages_matching_events_with_scope_and_window_fences() {
    let fixture = Fixture::new().await;
    fixture.store.prepare_event_window().await.unwrap();
    add_events(
        &fixture,
        [
            ("task_completed", PROJECT, "First match", "project"),
            ("work_checkpoint", PROJECT, "Unrelated", "project"),
            ("review_recorded", PROJECT, "Second match", "owner"),
            ("task_created", PROJECT, "Invisible match", "operator"),
            ("task_completed", OTHER_PROJECT, "Archived match", "project"),
        ],
    )
    .await;
    sqlx::query("UPDATE checklist.projects SET archived=true WHERE id=$1")
        .bind(OTHER_PROJECT)
        .execute(&fixture.pool)
        .await
        .unwrap();
    let (client, url, server) = serve(&fixture).await;
    let read = Reader {
        client,
        url,
        bearer: &fixture.owner.access_token,
    };
    let first = read.page(None, "MATCH", None).await;
    assert_eq!(first["total"], 2);
    assert_eq!(first["rows"][0]["kind"], "review_recorded");
    assert_eq!(first["rows"][0]["project_id"], PROJECT);
    assert!(first["rows"][0].get("seq").is_none());
    assert!(first["rows"][0]["data"].get("private_field").is_none());
    let next = first["next_cursor"].as_str().unwrap();
    add_events(
        &fixture,
        [("task_created", PROJECT, "Newest match", "project")],
    )
    .await;
    check_pages(&read, next).await;
    check_authority(&fixture, &read, next).await;
    server.abort();
}

async fn check_pages(read: &Reader<'_>, next: &str) {
    let second = read.page(None, "MATCH", Some(next)).await;
    assert_eq!(second["total"], 2);
    assert_eq!(second["rows"][0]["data"]["reason"], "First match");
    assert_eq!(second["has_more"], false);
    let back = second["previous_cursor"].as_str().unwrap();
    let first_again = read.page(None, "MATCH", Some(back)).await;
    assert_eq!(first_again["rows"][0]["data"]["reason"], "Second match");
    assert_eq!(read.page(None, "MATCH", None).await["total"], 3);
    let archived = read.page(Some(OTHER_PROJECT), "MATCH", None).await;
    assert_eq!(archived["rows"][0]["data"]["reason"], "Archived match");
    let mismatch = read
        .request(None, "Unrelated", Some(next))
        .send()
        .await
        .unwrap();
    assert_eq!(mismatch.status(), StatusCode::CONFLICT);
}

async fn check_authority(fixture: &Fixture, read: &Reader<'_>, next: &str) {
    let (_, machine) = fixture.machine(Permission::Read).await;
    let machine = Reader {
        client: read.client.clone(),
        url: read.url.clone(),
        bearer: &machine.access_token,
    };
    let reply = machine.request(None, "MATCH", None).send().await.unwrap();
    assert_eq!(reply.status(), StatusCode::FORBIDDEN);
    sqlx::query("UPDATE checklist.project_grants SET revoked_at=clock_timestamp() WHERE project_id=$1 AND issuer_id=$2")
        .bind(OTHER_PROJECT).bind(OWNER_ID).execute(&fixture.pool).await.unwrap();
    let reply = read
        .request(Some(OTHER_PROJECT), "MATCH", None)
        .send()
        .await
        .unwrap();
    assert_eq!(reply.status(), StatusCode::FORBIDDEN);
    let reply = read
        .request(None, "MATCH", Some(next))
        .send()
        .await
        .unwrap();
    assert_eq!(reply.status(), StatusCode::CONFLICT);
    let mut url = read.url.clone();
    url.query_pairs_mut()
        .extend_pairs([("surface", "requests"), ("project_id", PROJECT)]);
    let response = read
        .client
        .get(url)
        .bearer_auth(read.bearer)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

struct Reader<'a> {
    client: Client,
    url: Url,
    bearer: &'a str,
}

impl Reader<'_> {
    async fn fetch<const N: usize>(&self, query: [(&str, &str); N]) -> reqwest::Response {
        let mut url = self.url.clone();
        url.query_pairs_mut().extend_pairs(query);
        self.client
            .get(url)
            .bearer_auth(self.bearer)
            .send()
            .await
            .unwrap()
    }

    fn request(
        &self,
        project: Option<&str>,
        text: &str,
        cursor: Option<&str>,
    ) -> reqwest::RequestBuilder {
        let mut url = self.url.clone();
        url.query_pairs_mut().extend_pairs([
            ("surface", "activity"),
            ("text", text),
            ("limit", "1"),
        ]);
        if let Some(project) = project {
            url.query_pairs_mut().append_pair("project_id", project);
        }
        if let Some(cursor) = cursor {
            url.query_pairs_mut().append_pair("cursor", cursor);
        }
        self.client.get(url).bearer_auth(self.bearer)
    }

    async fn page(&self, project: Option<&str>, text: &str, cursor: Option<&str>) -> Value {
        let reply = self.request(project, text, cursor).send().await.unwrap();
        data(reply).await
    }
}

async fn data(reply: reqwest::Response) -> Value {
    assert_eq!(reply.status(), StatusCode::OK);
    assert_eq!(reply.headers()["cache-control"], "no-store");
    let body: Value = serde_json::from_str(&reply.text().await.unwrap()).unwrap();
    body["data"].clone()
}

async fn add_events<const N: usize>(fixture: &Fixture, rows: [(&str, &str, &str, &str); N]) {
    let events = rows
        .into_iter()
        .map(|(kind, project, reason, visibility)| EventDraft {
            id: Uuid::new_v4(),
            project_id: Some(project.to_owned()),
            entity_id: Some(project.to_owned()),
            actor: "fixture-owner".to_owned(),
            kind: kind.to_owned(),
            entity_kind: Some("project".to_owned()),
            entity_revision: Some(1),
            visibility: visibility.to_owned(),
            visibility_key: None,
            owner_proof_id: None,
            payload: json!({"reason":reason,"private_field":"fixture internal value"}),
        })
        .collect();
    finish_transaction(fixture.pool.begin().await.unwrap(), events, false)
        .await
        .unwrap();
}

async fn serve(fixture: &Fixture) -> (Client, Url, tokio::task::JoinHandle<()>) {
    let router = owner_inbox::router(
        fixture.store.clone(),
        fixture.service.clone(),
        WorkspaceCursorKey::new(1, &[41; 32]),
        |_, value| Json(value.clone()).into_response(),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = Url::parse(&format!(
        "http://{}/v1/workspace",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (Client::builder().no_proxy().build().unwrap(), url, server)
}
