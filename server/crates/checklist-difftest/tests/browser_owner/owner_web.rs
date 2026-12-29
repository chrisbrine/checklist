use super::*;
use checklist_store_runtime::identity::browser_protocol::{cursor_valid, strong_etag};
use reqwest::Response;

const PREFIX: &str = "/v1/owner/web";
const PROJECTS: &str = "/v1/projects";
const BOOTSTRAP: &str = "/v1/workspace/bootstrap";

struct Native<'a> {
    http: &'a Http,
    token: &'a str,
    selector: String,
}

impl Native<'_> {
    fn get(&self, path: &str) -> RequestBuilder {
        let path = path.replace("{p}", &self.selector);
        self.http
            .native
            .get(format!("{}{PREFIX}{path}", self.http.url))
            .bearer_auth(self.token)
    }

    async fn read(&self, path: &str) -> Value {
        let response = self.get(path).send().await.unwrap();
        check_headers(&response);
        assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
        let raw = response.bytes().await.unwrap();
        let json: Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(raw.as_ref(), serde_jcs::to_vec(&json).unwrap());
        json
    }
    async fn projection(&self, path: &str) -> Value {
        let mut reply = self.read(path).await;
        assert_eq!(reply["data"]["schema_version"], 1, "{path}");
        std::mem::take(&mut reply["data"])
    }
}

#[tokio::test]
async fn native_owner_web_reads_all_browser_dtos() {
    let f = seed_write_data().await;
    let agent = pickup_agent(&f).await;
    seed_ticket_sections(&f).await;
    let reader = writer(&f).await;
    let (http, _running) = Http::with_options(&f, None, true).await;
    let browser = Browser(&http, &reader);
    let native = Native {
        http: &http,
        token: &f.owner.access_token,
        selector: browser_selector::encode(PROJECT).unwrap(),
    };
    let received = seed_received(&browser, &agent).await;

    check_projects(&native).await;
    check_tickets(&native).await;
    let read_only = reader::enroll(&f).await;
    check_validators(&native, &Browser(&http, &read_only)).await;
    check_ticket_sections(&native).await;
    check_requests(&native).await;
    check_agents(&native, &agent.issuer_id, &received).await;
    check_authority(&native, &reader, &agent).await;
    check_uncovered_bootstrap(&f, &native).await;
}

async fn check_projects(native: &Native<'_>) {
    let list = native.read(PROJECTS).await;
    let projects = list["data"]["projects"].as_array().unwrap();
    assert_eq!(projects.len(), 2);
    for id in [fixtures::OTHER_PROJECT, PROJECT] {
        let selector = browser_selector::encode(id).unwrap();
        let item = projects.iter().find(|project| project["id"] == id).unwrap();
        assert_eq!(
            *item,
            json!({
                "id":id,"selector":selector,"name":id,"tickets_readable":true,
                "writable_actions":BrowserAction::ALL.map(BrowserAction::method)
            })
        );
    }
    let bootstrap = native.read(BOOTSTRAP).await;
    assert_eq!(bootstrap["data"], list["data"]);
    assert_eq!(bootstrap["events_covered"], true);
    assert!(cursor_valid(bootstrap["event_cursor"].as_str().unwrap()));

    check_project_sections(native).await;
}

async fn check_project_sections(native: &Native<'_>) {
    for (path, key, expected) in [
        ("/v1/projects/{p}", "selector", native.selector.as_str()),
        ("/v1/projects/{p}/policy", "project_id", PROJECT),
        ("/v1/projects/{p}/taxonomy", "project_id", PROJECT),
    ] {
        let detail = native.projection(path).await;
        assert_eq!(detail["item"][key], expected, "{path}");
    }

    for path in ["/v1/projects/{p}/triages", "/v1/projects/{p}/epics"] {
        let page = native.projection(path).await;
        assert!(page["rows"].is_array(), "{path}");
    }
}

async fn check_tickets(native: &Native<'_>) {
    for (path, project, count) in [
        ("/v1/tickets", Value::Null, "3"),
        ("/v1/projects/{p}/tickets", json!(PROJECT), "2"),
    ] {
        let reply = native.projection(path).await;
        check_ticket_page(&reply["tickets_page"], project, count);
    }
    let detail = native.projection("/v1/projects/{p}/tickets/ID-1").await;
    assert_eq!(detail["item"]["summary"]["id"], "ticket-one");
}

fn check_ticket_page(page: &Value, project: Value, count: &str) {
    assert_eq!(page["project_id"], project);
    assert_eq!(page["counts"]["scoped"], count);
    assert_eq!(page["counts"]["matched"], count);
    assert!(
        page["units"]
            .as_array()
            .unwrap()
            .iter()
            .any(|unit| { unit["kind"] == "ticket" && unit["ticket"]["id"] == "ticket-one" })
    );
    for facet in ["statuses", "tags", "epics", "triages"] {
        assert!(page["facets"][facet].is_array(), "{facet}");
    }
}

async fn check_validators(native: &Native<'_>, browser: &Browser<'_>) {
    let path = "/v1/tickets?limit=1";
    let first = native.get(path).send().await.unwrap();
    check_headers(&first);
    let tag = first.headers()[header::ETAG].to_str().unwrap().to_owned();
    assert!(strong_etag(&tag));
    let data = json_body(first).await;
    let owner = data["data"]["tickets_page"]["next_cursor"]
        .as_str()
        .unwrap();
    assert_eq!(
        native.read(&format!("{path}&cursor={owner}")).await["data"]["schema_version"],
        1
    );

    check_not_modified(native, path, &tag).await;

    let other = browser.read(path).send().await.unwrap();
    assert_eq!(other.status(), StatusCode::OK);
    assert_ne!(other.headers()[header::ETAG], tag);
    let data = json_body(other).await;
    let cursor = data["data"]["tickets_page"]["next_cursor"]
        .as_str()
        .unwrap();
    refused(
        native.get(&format!("{path}&cursor={cursor}")),
        StatusCode::CONFLICT,
        Some("CURSOR_RESET"),
    )
    .await;
    refused(
        browser.read(&format!("{path}&cursor={owner}")),
        StatusCode::CONFLICT,
        Some("CURSOR_RESET"),
    )
    .await;
}

async fn check_not_modified(native: &Native<'_>, path: &str, tag: &str) {
    let second = native
        .get(path)
        .header(header::IF_NONE_MATCH, tag)
        .send()
        .await
        .unwrap();
    assert_eq!(second.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(second.headers()[header::ETAG], tag);
    assert_eq!(second.headers()[header::CACHE_CONTROL], "no-store");
    assert!(second.bytes().await.unwrap().is_empty());
}

async fn check_ticket_sections(native: &Native<'_>) {
    for (path, row) in [
        (
            "/v1/projects/{p}/tickets/ticket-one/attempts",
            json!({"id":"attempt","checkpoint":"Checkpoint"}),
        ),
        (
            "/v1/projects/{p}/tickets/ticket-one/review",
            json!({"id":"gate","kind":"gate","manifest_id":"manifest"}),
        ),
        ("/v1/projects/{p}/tickets/ticket-one/relations", Value::Null),
        (
            "/v1/projects/{p}/tickets/ticket-one/attachments",
            Value::Null,
        ),
        (
            "/v1/projects/{p}/history?task_id=ticket-one",
            json!({"text_preview":"Owner note"}),
        ),
    ] {
        let reply = native.projection(path).await;
        assert_eq!(reply["project_id"], PROJECT, "{path}");
        assert_eq!(reply["parent_id"], "ticket-one", "{path}");
        check_row(&reply["rows"], &row, path);
    }
}

fn check_row(rows: &Value, expected: &Value, path: &str) {
    let rows = rows.as_array().unwrap();
    if let Some(fields) = expected.as_object() {
        for (key, value) in fields {
            assert_eq!(rows[0][key], *value, "{path}");
        }
    } else {
        assert!(rows.is_empty(), "{path}");
    }
}

async fn check_requests(native: &Native<'_>) {
    let inbox = native
        .projection("/v1/workspace?surface=requests&project_id={p}")
        .await;
    assert_eq!(inbox["project_id"], PROJECT);
    assert!(
        inbox["rows"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["id"] == "answer")
    );
    let detail = native.projection("/v1/projects/{p}/requests/answer").await;
    assert_eq!(detail["item"]["summary"]["id"], "answer");
    assert_eq!(detail["item"]["fields"], json!([]));
}

async fn check_agents(native: &Native<'_>, session: &str, message: &str) {
    for (path, selected) in [
        ("/v1/agents/roster?project_id={p}", "browser-write-machine"),
        ("/v1/agents?project_id={p}", session),
    ] {
        let page = native.projection(path).await;
        assert_eq!(page["rows"][0]["id"], selected, "{path}");
    }

    let path = format!("/v1/agents/{session}/received?project_id={{p}}");
    let page = native.projection(&path).await;
    assert_eq!(page["rows"][0]["message_id"], message);
    let response = native
        .get(&format!("{path}&message_id={message}"))
        .send()
        .await
        .unwrap();
    check_headers(&response);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/plain; charset=utf-8"
    );
    assert_eq!(response.text().await.unwrap(), "Owner message");
}

async fn check_authority(native: &Native<'_>, reader: &Reader, agent: &Credentials) {
    let http = native.http;
    let route = format!("{PREFIX}{PROJECTS}");
    for token in [&reader.credentials.access_token, &agent.access_token] {
        let reply = http
            .native
            .get(format!("{}{route}", http.url))
            .bearer_auth(token)
            .send()
            .await
            .unwrap();
        assert!(matches!(
            reply.status(),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
        ));
    }
    let request = http.browser_request(&http.gateway, Method::GET, &route, reader);
    let reply = request.send().await.unwrap();
    assert_eq!(reply.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        json_body(reply).await["error"]["details"]["reason"],
        "browser_route_forbidden"
    );

    let escaped = native.selector.replacen("p1_", "%701_", 1);
    refused(
        native.get(&format!("/v1/projects/{escaped}/tickets")),
        StatusCode::NOT_FOUND,
        None,
    )
    .await;
    refused(
        native.get(&format!(
            "/v1/workspace?surface=requests&project_id={escaped}"
        )),
        StatusCode::BAD_REQUEST,
        None,
    )
    .await;
}

async fn check_uncovered_bootstrap(f: &Fixture, native: &Native<'_>) {
    sqlx::query("UPDATE checklist.projects SET archived=true WHERE id=$1")
        .bind(fixtures::OTHER_PROJECT)
        .execute(&f.pool)
        .await
        .unwrap();
    let projects = native.read(PROJECTS).await;
    assert_eq!(projects["data"]["projects"].as_array().unwrap().len(), 1);
    sqlx::query(
        "UPDATE checklist.project_grants SET revoked_at=clock_timestamp() WHERE issuer_id=$1",
    )
    .bind(fixtures::OWNER_ID)
    .execute(&f.pool)
    .await
    .unwrap();
    assert_eq!(
        native.read(BOOTSTRAP).await,
        json!({
            "data":{"projects":[],"has_more":false,"next_cursor":null},
            "events_covered":false,"event_cursor":null,"has_integrations":false
        })
    );
}

async fn json_body(response: Response) -> Value {
    serde_json::from_slice(&response.bytes().await.unwrap()).unwrap()
}

fn check_headers(response: &Response) {
    assert_eq!(response.status(), StatusCode::OK, "{}", response.url());
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(
        response.headers()[header::X_CONTENT_TYPE_OPTIONS],
        "nosniff"
    );
}

async fn seed_received(browser: &Browser<'_>, agent: &Credentials) -> String {
    browser
        .submit(
            MESSAGE,
            &json!({"task_id":"ticket-one","body":"Owner note"}),
        )
        .await;
    let receipt = browser
        .submit(
            MESSAGE,
            &json!({
                "body":"Owner message","recipient":{"kind":"session","session_id":agent.issuer_id}
            }),
        )
        .await;
    receipt["result"]["message_id"].as_str().unwrap().to_owned()
}

async fn seed_ticket_sections(f: &Fixture) {
    sqlx::raw_sql(
        "INSERT INTO checklist.attempts(project_id,id,revision,task_id,phase,state,started_at,details)
         VALUES ('project-identity','attempt',1,'ticket-one','implementation','released',now(),'{\"progress\":\"Checkpoint\"}');
         INSERT INTO checklist.manifests(project_id,id,revision,task_id,digest,acceptance_revision,created_at)
         VALUES ('project-identity','manifest',1,'ticket-one',decode(repeat('2b',32),'hex'),1,now());
         INSERT INTO checklist.review_requests(project_id,id,revision,task_id,manifest_id,gate,state,created_at)
         VALUES ('project-identity','gate',1,'ticket-one','manifest','review','pending',now());",
    ).execute(&f.pool).await.unwrap();
}
