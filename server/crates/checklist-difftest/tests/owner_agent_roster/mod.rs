//! Owner roster and session overview against real enrollment and disposable PostgreSQL.

#[path = "fixture.rs"]
mod fixture;
pub(crate) use checklist_difftest_support::identity as identity_fixture;

use fixture::{Fixture, HOST_NAME, PRIMARY_HOST, ROSTER, SECONDARY_HOST};
use identity_fixture::{OTHER_PROJECT, PROJECT};
use reqwest::{Response, StatusCode, header};
use serde_json::{Value, json};
use time::{OffsetDateTime, UtcOffset, format_description::well_known::Rfc3339};

#[checklist_test_pg::pg_test]
async fn roster_groups_current_agents_and_scopes_work() {
    let f = Fixture::new().await;
    let live = data(f.owner(&ROSTER, &[]).send().await.unwrap()).await;
    assert_eq!(ids(&live["items"], "project_id"), [OTHER_PROJECT, PROJECT]);
    check_live_computers(&f, &live["items"][1]["computers"]);
    check_work_scopes(&f, &live["items"]);

    let quiet = data(
        f.owner(&ROSTER, &[("include_quiet", "true")])
            .send()
            .await
            .unwrap(),
    )
    .await;
    check_quiet_sessions(&f, &quiet);
    f.check_unchanged().await;
}

fn check_live_computers(f: &Fixture, computers: &Value) {
    assert_eq!(
        ids(computers, "computer_id"),
        [SECONDARY_HOST, PRIMARY_HOST]
    );
    assert_eq!(ids(computers, "name"), [HOST_NAME, HOST_NAME]);
    assert_eq!(ids(computers, "name_source"), ["reported", "reported"]);
    assert_eq!(ids(computers, "platform"), ["macos", "linux"]);
    assert!(computers[1].get("machine_id").is_none());
    assert_eq!(
        ids(&computers[0]["agents"], "session_id"),
        [f.id("secondary")]
    );
    let agents = &computers[1]["agents"];
    let mut tied = [f.id("recent-a"), f.id("recent-z")];
    tied.sort_unstable();
    assert_eq!(
        ids(agents, "session_id"),
        [
            f.id("cohost"),
            f.id("orchestrator"),
            f.id("working"),
            tied[0],
            tied[1]
        ]
    );
    assert_eq!(ids(agents, "state"), ["active"; 5]);
    let working = agent(agents, f.id("working"));
    assert_eq!(working["provider"], "codex");
    assert_eq!(working["model"], "Fixture model");
    assert_stated_role(&working["stated_role"], "planner", "Planning today's work");
    assert_eq!(
        utc(&working["started_at"]),
        OffsetDateTime::parse("2026-11-30T10:10:11Z", &Rfc3339).unwrap()
    );
    let last_contact = &agent(agents, f.id("cohost"))["last_seen"];
    assert_eq!(utc(&computers[1]["last_seen"]), utc(last_contact));
    assert!(utc(last_contact) > utc(&working["last_seen"]));
}

fn check_work_scopes(f: &Fixture, projects: &Value) {
    let work = &agent(&projects[1]["computers"][1]["agents"], f.id("working"))["work"];
    assert_eq!(ids(work, "role"), ["reviewer", "implementer"]);
    assert_eq!(ids(work, "key"), ["ID-2", "ID-1"]);
    assert_eq!(
        ids(work, "title"),
        ["Review independently", "Implement change"]
    );
    assert_eq!(ids(work, "status"), ["Review", "Active"]);
    assert_stated_role(
        &work[0]["stated_role"],
        "tester",
        "Checking the review fixture",
    );
    assert_eq!(work[1]["stated_role"], Value::Null);
    assert!(utc(&work[0]["since"]) > utc(&work[1]["since"]));
    let other = &projects[0]["computers"][0]["agents"];
    assert_eq!(ids(other, "session_id"), [f.id("working")]);
    assert_eq!(ids(&other[0]["work"], "id"), ["other-claim"]);
    assert_eq!(other[0]["work"][0]["stated_role"], Value::Null);

    let orchestration =
        &agent(&projects[1]["computers"][1]["agents"], f.id("orchestrator"))["work"];
    assert_eq!(ids(orchestration, "role"), ["orchestrator"]);
    assert_eq!(ids(orchestration, "kind"), ["triage"]);
    assert_eq!(ids(orchestration, "key"), ["Planning round"]);
    assert_stated_role(
        &orchestration[0]["stated_role"],
        "other",
        "Holding the plan open",
    );
    utc(&orchestration[0]["since"]);
}

fn assert_stated_role(value: &Value, role: &str, note: &str) {
    utc(&value["stated_at"]);
    assert_eq!(
        *value,
        json!({"role":role,"note":note,"stated_at":value["stated_at"]})
    );
}

fn check_quiet_sessions(f: &Fixture, roster: &Value) {
    let projects = &roster["items"];
    assert_eq!(
        ids(projects, "project_id"),
        ["quiet-project", OTHER_PROJECT, PROJECT]
    );
    let computers = projects[2]["computers"].as_array().unwrap();
    let primary = agent(&projects[2]["computers"], PRIMARY_HOST);
    let agents = &primary["agents"];
    let quiet = agent(agents, f.id("quiet"));
    assert_eq!(quiet["state"], "quiet");
    assert_eq!(agents.as_array().unwrap().last().unwrap(), quiet);
    assert_eq!(quiet["work"], json!([]));
    assert_eq!(quiet["stated_role"], Value::Null);
    check_unknown_host(agent(&projects[2]["computers"], "unknown"));
    assert_eq!(computers.len(), 4);
    let second_scope = &projects[1]["computers"][0]["agents"];
    let orchestrator = agent(second_scope, f.id("orchestrator"));
    assert_eq!(orchestrator["state"], "quiet");
    assert_eq!(orchestrator["work"], json!([]));
}

fn check_unknown_host(unknown: &Value) {
    assert_eq!(unknown["name"], "Host identity unavailable");
    assert_eq!(unknown["name_source"], "derived");
    assert_eq!(unknown["platform"], "unknown");
    assert_eq!(unknown["agents"][0]["provider"], "other");
    assert_eq!(unknown["agents"][0]["state"], "quiet");
    assert_eq!(unknown["agents"][0]["last_seen"], Value::Null);
    assert_eq!(unknown["last_seen"], Value::Null);
}

#[checklist_test_pg::pg_test]
async fn roster_derives_legacy_host_names_without_mutating_enrollments() {
    let f = Fixture::new().await;
    let other_session = f.enroll_same_workspace_legacy_agent().await;
    let enrolled = f.enrolled_hosts().await;
    let query = [("project_id", PROJECT), ("include_quiet", "true")];
    let roster = data(f.owner(&ROSTER, &query).send().await.unwrap()).await;
    let computers = roster["items"][0]["computers"].as_array().unwrap();
    let legacy = check_legacy_host(&f, computers, f.id("legacy")).await;
    let other = check_legacy_host(&f, computers, &other_session).await;
    assert_ne!(legacy["computer_id"], other["computer_id"]);
    assert_eq!(f.enrolled_hosts().await, enrolled);
}

async fn check_legacy_host<'a>(f: &Fixture, computers: &'a [Value], session: &str) -> &'a Value {
    let host = computers
        .iter()
        .find(|row| ids(&row["agents"], "session_id").contains(&session))
        .unwrap();
    check_derived_host(host);
    let path = ["v1", "agents", session, "overview"];
    let overview = data(f.owner(&path, &[]).send().await.unwrap()).await;
    for key in ["computer_id", "name", "platform", "name_source"] {
        assert_eq!(overview["computer"][key], host[key]);
    }
    host
}

fn check_derived_host(legacy: &Value) {
    assert_eq!(legacy["name_source"], "derived");
    assert_eq!(legacy["platform"], "unknown");
    assert!(legacy.get("machine_id").is_none());
    let id = legacy["computer_id"].as_str().unwrap();
    let hash = id.strip_prefix("legacy:").unwrap();
    assert_eq!(hash.len(), 64);
    assert!(hash.bytes().all(|byte| byte.is_ascii_hexdigit()));
    assert_eq!(legacy["name"], &hash[..12]);
}

#[checklist_test_pg::pg_test]
async fn roster_pages_revalidate_by_query_content_and_owner_coverage() {
    let f = Fixture::new().await;
    let first = f.owner(&ROSTER, &[("limit", "1")]).send().await.unwrap();
    assert_eq!(first.headers()[header::CACHE_CONTROL], "no-store");
    let tag = first.headers()[header::ETAG].clone();
    let first = data(first).await;
    assert_eq!(ids(&first["items"], "project_id"), [OTHER_PROJECT]);
    let cursor = first["next"].as_str().unwrap();
    let last = f
        .owner(&ROSTER, &[("limit", "1"), ("cursor", cursor)])
        .header(header::IF_NONE_MATCH, tag)
        .send()
        .await
        .unwrap();
    let last = data(last).await;
    assert_eq!(ids(&last["items"], "project_id"), [PROJECT]);
    assert_eq!(last["next"], Value::Null);
    let wrong_query = [
        ("limit", "1"),
        ("cursor", cursor),
        ("include_quiet", "true"),
    ];
    denied(
        f.owner(&ROSTER, &wrong_query).send().await.unwrap(),
        StatusCode::CONFLICT,
        "CURSOR_RESET",
    )
    .await;
    check_conditional_queries(&f).await;
    f.revoke_coverage(OTHER_PROJECT).await;
    let old = f
        .owner(&ROSTER, &[("limit", "1"), ("cursor", cursor)])
        .send()
        .await
        .unwrap();
    denied(old, StatusCode::CONFLICT, "CURSOR_RESET").await;
    let denied_scope = f
        .owner(&ROSTER, &[("project_id", OTHER_PROJECT)])
        .send()
        .await
        .unwrap();
    denied(denied_scope, StatusCode::FORBIDDEN, "FORBIDDEN").await;
}

async fn check_conditional_queries(f: &Fixture) {
    let complete = f.owner(&ROSTER, &[]).send().await.unwrap();
    assert_eq!(complete.status(), StatusCode::OK);
    let etag = complete.headers()[header::ETAG].clone();
    let mine = || {
        f.owner(&ROSTER, &[])
            .header(header::IF_NONE_MATCH, etag.clone())
    };
    let reaffirmed = mine().send().await.unwrap();
    assert_eq!(reaffirmed.status(), StatusCode::NOT_MODIFIED);
    assert!(reaffirmed.bytes().await.unwrap().is_empty());
    let changed_query = f
        .owner(&ROSTER, &[("limit", "24")])
        .header(header::IF_NONE_MATCH, etag.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(changed_query.status(), StatusCode::OK);
    assert_ne!(changed_query.headers()[header::ETAG], etag);
    f.rename_work().await;
    let changed = mine().send().await.unwrap();
    assert_eq!(changed.status(), StatusCode::OK);
    assert_ne!(changed.headers()[header::ETAG], etag);
}

#[checklist_test_pg::pg_test]
async fn roster_revalidates_and_reorders_when_a_host_is_renamed() {
    let f = Fixture::new().await;
    let project = [("project_id", PROJECT)];
    let initial = f.owner(&ROSTER, &project).send().await.unwrap();
    let tag = initial.headers()[header::ETAG].clone();
    let initial = data(initial).await;
    assert_eq!(
        ids(&initial["items"][0]["computers"], "computer_id"),
        [SECONDARY_HOST, PRIMARY_HOST]
    );

    f.rename_primary_host("A Studio Desk").await;
    let changed = f
        .owner(&ROSTER, &project)
        .header(header::IF_NONE_MATCH, tag.clone())
        .send()
        .await
        .unwrap();
    assert_ne!(changed.headers()[header::ETAG], tag);
    let changed = data(changed).await;
    let computers = &changed["items"][0]["computers"];
    assert_eq!(
        ids(computers, "computer_id"),
        [PRIMARY_HOST, SECONDARY_HOST]
    );
    assert_eq!(ids(computers, "name"), ["A Studio Desk", HOST_NAME]);
}

#[checklist_test_pg::pg_test]
async fn roster_obeys_project_count_and_whole_response_byte_budget() {
    let f = Fixture::new().await;
    f.seed_more_projects(false).await;
    let quiet = [("include_quiet", "true")];
    let standard = data(f.owner(&ROSTER, &quiet).send().await.unwrap()).await;
    assert_eq!(standard["items"].as_array().unwrap().len(), 25);
    assert!(standard["next"].is_string());
    let largest = [("include_quiet", "true"), ("limit", "50")];
    let fifty = data(f.owner(&ROSTER, &largest).send().await.unwrap()).await;
    assert_eq!(fifty["items"].as_array().unwrap().len(), 50);
    let invalid = f.owner(&ROSTER, &[("limit", "51")]).send().await.unwrap();
    denied(invalid, StatusCode::BAD_REQUEST, "INVALID_INPUT").await;

    f.seed_more_projects(true).await;
    let response = f.owner(&ROSTER, &largest).send().await.unwrap();
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let capped = data(response).await;
    let project_ids = ids(&capped["items"], "project_id");
    assert!(!project_ids.is_empty() && project_ids.len() < 3);
    assert_eq!(project_ids[0], "bulk-01");
    for project in capped["items"].as_array().unwrap() {
        assert_eq!(
            project["computers"][0]["agents"].as_array().unwrap().len(),
            410
        );
    }
    let cursor = capped["next"].as_str().unwrap();
    let args = [
        ("include_quiet", "true"),
        ("limit", "50"),
        ("cursor", cursor),
    ];
    let continuation = data(f.owner(&ROSTER, &args).send().await.unwrap()).await;
    assert_eq!(
        continuation["items"][0]["project_id"],
        format!("bulk-{:02}", project_ids.len() + 1)
    );
}

#[checklist_test_pg::pg_test]
async fn overview_reuses_scoped_received_rows_and_refuses_unowned_coverage() {
    let f = Fixture::new().await;
    let session = f.id("working");
    let overview = ["v1", "agents", session, "overview"];
    let received = ["v1", "agents", session, "received"];
    let project = [("project_id", PROJECT)];
    let all = data(f.owner(&overview, &[]).send().await.unwrap()).await;
    assert_eq!(all["session_id"], session);
    assert_eq!(
        ids(&all["projects"], "project_id"),
        [OTHER_PROJECT, PROJECT]
    );
    assert_eq!(all["computer"]["computer_id"], PRIMARY_HOST);
    assert_eq!(all["computer"]["name"], HOST_NAME);
    assert_eq!(all["computer"]["name_source"], "reported");
    assert_eq!(all["computer"]["platform"], "linux");
    assert!(all["computer"].get("machine_id").is_none());
    assert_eq!(
        ids(&all["work"], "id"),
        ["review", "implementation", "other-claim"]
    );
    assert_stated_role(&all["stated_role"], "planner", "Planning today's work");

    let scoped = data(f.owner(&overview, &project).send().await.unwrap()).await;
    let first = data(f.owner(&received, &project).send().await.unwrap()).await;
    assert_eq!(ids(&scoped["projects"], "project_id"), [PROJECT]);
    assert_eq!(ids(&scoped["work"], "id"), ["review", "implementation"]);
    assert_eq!(ids(&first["items"], "message_id"), ["scoped-note"]);
    assert_eq!(scoped["received"]["items"], first["items"]);
    assert_eq!(scoped["received"]["next_cursor"], first["next_cursor"]);
    check_overview_refusals(&f, &overview).await;
}

async fn check_overview_refusals(f: &Fixture, overview: &[&str]) {
    let worker = &f.sessions["working"].access_token;
    let machine = &f.primary.access_token;
    for (path, token) in [
        (&ROSTER[..], worker),
        (overview, worker),
        (&ROSTER[..], machine),
        (overview, machine),
    ] {
        let response = f.get(token, path, &[]).send().await.unwrap();
        denied(response, StatusCode::FORBIDDEN, "FORBIDDEN").await;
    }
    for name in ["ended", "revoked", "closed"] {
        let path = ["v1", "agents", f.id(name), "overview"];
        let response = f.owner(&path, &[]).send().await.unwrap();
        denied(response, StatusCode::NOT_FOUND, "NOT_FOUND").await;
    }
    f.revoke_coverage(OTHER_PROJECT).await;
    let response = f
        .owner(overview, &[("project_id", OTHER_PROJECT)])
        .send()
        .await
        .unwrap();
    denied(response, StatusCode::FORBIDDEN, "FORBIDDEN").await;
}

fn ids<'a>(rows: &'a Value, key: &str) -> Vec<&'a str> {
    rows.as_array()
        .unwrap()
        .iter()
        .map(|row| row[key].as_str().unwrap())
        .collect()
}

fn agent<'a>(rows: &'a Value, id: &str) -> &'a Value {
    rows.as_array()
        .unwrap()
        .iter()
        .find(|row| row["session_id"] == id || row["computer_id"] == id)
        .unwrap()
}

fn utc(value: &Value) -> OffsetDateTime {
    let stamp = OffsetDateTime::parse(value.as_str().unwrap(), &Rfc3339).unwrap();
    assert_eq!(stamp.offset(), UtcOffset::UTC);
    stamp
}

async fn data(response: Response) -> Value {
    let status = response.status();
    let bytes = response.bytes().await.unwrap();
    assert_eq!(
        status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
    assert!(bytes.len() <= 256 * 1024);
    let mut value: Value = serde_json::from_slice(&bytes).unwrap();
    value.get_mut("data").unwrap().take()
}

async fn denied(response: Response, status: StatusCode, code: &str) {
    assert_eq!(response.status(), status);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let bytes = response.bytes().await.unwrap();
    let payload: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(payload["error"]["code"], code);
}
