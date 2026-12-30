//! Needs You against the real owner credentials and a disposable PostgreSQL store.

pub use checklist_difftest_support::identity as identity_fixture;
#[path = "owner_inbox/manifest.rs"]
mod manifest;
#[path = "owner_inbox/request.rs"]
mod request;

use axum::{
    Json,
    http::Extensions,
    response::{IntoResponse, Response},
};
use checklist_domain::identity::{Audience, Permission};
use checklist_store_media_authoring::Method;
use checklist_store_owner_service::owner_inbox::WorkspaceCursorKey;
use identity_fixture::{
    Fixture, Key, OTHER_PROJECT, OWNER_ID, PROJECT, native_binding, pair, sign_command,
};
use serde_json::{Value, json};

fn reply(_: &Extensions, value: &Value) -> Response {
    Json(value).into_response()
}

#[checklist_test_pg::pg_test]
async fn pages_count_only_actionable_rows_and_fence_scope() {
    let fixture = Fixture::new().await;
    fixture.store.prepare_event_window().await.unwrap();
    seed_request_statuses(&fixture).await;
    let round = media_draft(&fixture).await;
    let key = Key::new();
    let issued = fixture
        .machine_approval("inbox-fixture-machine", &key, Permission::Read)
        .await;
    let machine = pair(&fixture.service, Audience::Machine, &issued, &key).await;
    let agent = fixture.agent(&key, &machine, &native_binding()).await;

    let (client, url, task) = serve_inbox(&fixture).await;
    let read = |token: &str, status: &str, cursor: Option<&str>| {
        client
            .get(inbox_url(&url, status, cursor))
            .bearer_auth(token)
    };
    for credential in [&agent, &machine] {
        assert_eq!(
            read(&credential.access_token, "open", None)
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
    }
    let token = &fixture.owner.access_token;
    let read = |status: &str, cursor: Option<&str>| read(token, status, cursor);
    let first_cursor = check_open_pages(read).await;
    check_media_view(&client, &url, token, &round).await;
    check_filtered_pages(read).await;
    check_legacy_page_and_hidden_approval(&client, &url, token, &issued.approval_id.to_string())
        .await;
    check_inbox_fences(&fixture, read, &first_cursor).await;
    task.abort();
}

async fn seed_request_statuses(fixture: &Fixture) {
    for (id, state, snoozed) in [
        ("open-request", "pending", false),
        ("snoozed-request", "pending", true),
        ("answered-request", "answered", false),
    ] {
        sqlx::query(
            "INSERT INTO checklist.human_requests
             (project_id,id,revision,requester_kind,requester_label,form_revision,blocking,state,
              owner_snoozed,created_at,form)
             VALUES ($1,$2,1,'system','Fixture',1,false,$3,$4,clock_timestamp(),jsonb_build_object('title',$2::text))",
        ).bind(OTHER_PROJECT).bind(id).bind(state).bind(snoozed)
            .execute(&fixture.pool).await.unwrap();
    }
}

async fn serve_inbox(
    fixture: &Fixture,
) -> (reqwest::Client, reqwest::Url, tokio::task::JoinHandle<()>) {
    let routes = checklist_api_identity::owner_workspace::router(
        fixture.store.clone(),
        fixture.service.clone(),
        WorkspaceCursorKey::new(1, &[1; 32]),
        reply,
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = reqwest::Url::parse(&format!(
        "http://{}/v1/workspace",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let task = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    (client, url, task)
}

fn inbox_url(url: &reqwest::Url, status: &str, cursor: Option<&str>) -> reqwest::Url {
    let mut url = url.clone();
    url.query_pairs_mut().extend_pairs([
        ("surface", "requests"),
        ("owner_inbox_status", status),
        ("limit", "1"),
    ]);
    if let Some(cursor) = cursor {
        url.query_pairs_mut().append_pair("cursor", cursor);
    }
    url
}

async fn check_open_pages(read: impl Fn(&str, Option<&str>) -> reqwest::RequestBuilder) -> String {
    let response = read("open", None).send().await.unwrap();
    assert_eq!(response.headers()["cache-control"], "no-store");
    let first = inbox(response).await;
    assert_eq!(first["actionable_count"], 2);
    assert_eq!(first["rows"][0]["id"], "open-request");
    let first_cursor = first["next_cursor"].as_str().unwrap();
    check_cursor_validation(&read, first_cursor).await;
    check_cursor_pages(read, first_cursor).await;
    first_cursor.to_owned()
}

async fn check_cursor_validation(
    read: impl Fn(&str, Option<&str>) -> reqwest::RequestBuilder,
    first_cursor: &str,
) {
    assert_reset(read("snoozed", Some(first_cursor)).send().await.unwrap()).await;
    let tampered = format!("{}A", &first_cursor[..first_cursor.len() - 2]);
    assert_reset(read("open", Some(&tampered)).send().await.unwrap()).await;
}

async fn check_cursor_pages(
    read: impl Fn(&str, Option<&str>) -> reqwest::RequestBuilder,
    first_cursor: &str,
) {
    let second = inbox(read("open", Some(first_cursor)).send().await.unwrap()).await;
    assert_eq!(second["actionable_count"], 2);
    assert_eq!(second["rows"][0]["id"], "request");
    assert_eq!(
        second["has_more"], false,
        "a ready media review must not reach Needs You"
    );
}

/// Pending media decisions have their own list, count and cursor scope.
async fn check_media_view(
    client: &reqwest::Client,
    url: &reqwest::Url,
    token: &str,
    round: &Value,
) {
    let read = |status: &str, cursor: Option<&str>, extra: &[(&str, &str)]| {
        let mut url = inbox_url(url, status, cursor);
        url.query_pairs_mut().extend_pairs(extra);
        client.get(url).bearer_auth(token).send()
    };
    let media = ("owner_inbox_kind", "media");
    check_media_row(
        &inbox(read("open", None, &[media]).await.unwrap()).await,
        round,
    );
    for (status, extra) in [
        ("answered", &[media][..]),
        ("open", &[media, ("owner_inbox_id", "item")][..]),
        ("open", &[media, ("owner_inbox_project_id", PROJECT)][..]),
    ] {
        assert_eq!(read(status, None, extra).await.unwrap().status(), 400);
    }
    let requests = inbox(read("open", None, &[]).await.unwrap()).await;
    let crossed = read("open", requests["next_cursor"].as_str(), &[media]);
    assert_reset(crossed.await.unwrap()).await;
}

fn check_media_row(page: &Value, round: &Value) {
    let row = &page["rows"][0];
    assert_eq!(
        json!([
            page["status"],
            page["actionable_count"],
            page["has_more"],
            row["kind"],
            row["round_id"],
            row["title"],
            row["publication_ready"]
        ]),
        json!(["open", 1, false, "media", round, "Ready", true])
    );
}

async fn check_filtered_pages(read: impl Fn(&str, Option<&str>) -> reqwest::RequestBuilder) {
    for (status, id) in [
        ("snoozed", "snoozed-request"),
        ("answered", "answered-request"),
    ] {
        let page = inbox(read(status, None).send().await.unwrap()).await;
        assert_eq!(page["actionable_count"], 2);
        assert_eq!(page["rows"][0]["id"], id);
        assert_eq!(page["has_more"], false);
    }
}

async fn check_legacy_page_and_hidden_approval(
    client: &reqwest::Client,
    url: &reqwest::Url,
    token: &str,
    approval: &str,
) {
    let mut legacy_url = url.clone();
    legacy_url
        .query_pairs_mut()
        .append_pair("surface", "requests");
    let legacy = response_body(
        client
            .get(legacy_url)
            .bearer_auth(token)
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(legacy["data"]["total"], 2);
    assert_eq!(legacy["data"]["needs_you_count"], 2);
    assert!(legacy["data"].get("owner_inbox").is_none());
    let mut approval_url = inbox_url(url, "open", None);
    approval_url.query_pairs_mut().extend_pairs([
        ("owner_inbox_kind", "approval"),
        ("owner_inbox_id", approval),
    ]);
    assert_eq!(
        client
            .get(approval_url)
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
}

async fn check_inbox_fences(
    fixture: &Fixture,
    read: impl Fn(&str, Option<&str>) -> reqwest::RequestBuilder,
    first_cursor: &str,
) {
    sqlx::query("UPDATE checklist.human_requests SET revision=revision+1 WHERE project_id=$1 AND id='request'")
        .bind(PROJECT).execute(&fixture.pool).await.unwrap();
    assert_reset(read("open", Some(first_cursor)).send().await.unwrap()).await;
    let current = inbox(read("open", None).send().await.unwrap()).await;
    sqlx::query("UPDATE checklist.project_grants SET revoked_at=clock_timestamp() WHERE issuer_id=$1 AND project_id=$2")
        .bind(OWNER_ID).bind(OTHER_PROJECT).execute(&fixture.pool).await.unwrap();
    assert_reset(
        read("open", current["next_cursor"].as_str())
            .send()
            .await
            .unwrap(),
    )
    .await;
    let current = inbox(read("open", None).send().await.unwrap()).await;
    assert_eq!(current["actionable_count"], 1);
    assert_eq!(current["rows"][0]["id"], "request");
}

async fn inbox(response: reqwest::Response) -> Value {
    let status = response.status();
    let body = response_body(response).await;
    assert_eq!(status, 200, "{body}");
    body["data"]["owner_inbox"].clone()
}

async fn assert_reset(response: reqwest::Response) {
    assert_eq!(response.status(), 409);
    assert_eq!(
        response_body(response).await["error"]["code"],
        "CURSOR_RESET"
    );
}

async fn response_body(response: reqwest::Response) -> Value {
    serde_json::from_slice(&response.bytes().await.unwrap()).unwrap()
}

async fn media_draft(fixture: &Fixture) -> Value {
    let type_id = "inbox-type";
    let definition = "inbox-definition";
    let schema = json!({"schema_version":1,"id":type_id,"name":"Inbox","fields":[],"slots":[
        {"id":"text","kind":"text","required":true}],
        "layout":{"kind":"text_compare","review_in_draft":true}});
    for (id, family, state, body) in [
        (
            type_id,
            "media_review_type",
            Some("enabled"),
            json!({"enabled":true,"adopted_revision_id":definition,"draft_revision_id":definition}),
        ),
        (
            definition,
            "media_review_type_revision",
            None,
            json!({"type_id":type_id,"schema":schema,"rubric":""}),
        ),
    ] {
        sqlx::query(
            "INSERT INTO checklist.media_records(id,project_id,revision,family,type_id,state,details,authored_at)
             VALUES($1,$2,1,$3,$4,$5,$6::jsonb || jsonb_build_object('created_at','2026-12-02T00:00:00Z',
                'record_references',jsonb_build_array()),clock_timestamp())",
        ).bind(id).bind(PROJECT).bind(family).bind(body["type_id"].as_str()).bind(state)
            .bind(body).execute(&fixture.pool).await.unwrap();
    }
    let round = author(
        fixture,
        Method::RoundCreate,
        json!({"type_id":type_id,"title":"Inbox Draft"}),
    )
    .await;
    let round = round["id"].clone();
    author(
        fixture,
        Method::ItemCreate,
        json!({"round_id":round,"title":"Ready",
        "candidates":[{"slots":[{"slot_id":"text","text":"Ready original"}]}]}),
    )
    .await;
    author(
        fixture,
        Method::ItemCreate,
        json!({"round_id":round,"title":"Unready"}),
    )
    .await;
    round
}

async fn author(fixture: &Fixture, method: Method, args: Value) -> Value {
    use checklist_store_admission::{ReceiptBody, ReceiptOutcome, Terminal};
    let signed = sign_command(fixture, method.name(), Some(PROJECT), &args).await;
    let receipt = fixture
        .service
        .write_media(
            &fixture.owner.access_token,
            method,
            PROJECT,
            &args,
            signed.mutation(),
        )
        .await
        .unwrap();
    match receipt.outcome {
        ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(data))) => data,
        outcome => panic!("media fixture command failed: {outcome:?}"),
    }
}
