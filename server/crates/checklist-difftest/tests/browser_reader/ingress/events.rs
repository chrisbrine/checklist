use super::{Fixture, Http, Method, PROJECT, Reader, StatusCode, body, enroll, json};
use checklist_store_events::{EventDraft, finish_transaction};
use std::time::Duration;

pub(super) async fn assert_quiet_creation_wake(f: &Fixture, http: &Http, reader: &Reader) {
    let request = |path: &str| http.browser_request(&http.gateway, Method::GET, path, reader);
    let before = body(request("/v1/workspace/bootstrap")).await;
    assert!(
        !before["data"]["projects"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == "quiet-created")
    );
    let cursor = before["event_cursor"].as_str().unwrap();
    let (mut open, _) =
        open_ready_stream(request("/v1/events").header("Last-Event-ID", cursor)).await;
    // Quiet project INSERT with no events row and no project_grants row must wake
    // via browser_project_membership_authority and close the already-open stream.
    sqlx::query(
        "INSERT INTO checklist.projects
         (id,revision,name,key_prefix,agent_rule_changes,policy_revision,taxonomy_revision,
          settings_revision,context_revision,closed_days,next_ticket_number,next_epic_number,
          next_triage_number)
         VALUES ('quiet-created',1,'Quiet Created','QC','allowed',1,1,1,1,30,1,1,1)",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    let next = tokio::time::timeout(Duration::from_secs(5), open.chunk())
        .await
        .expect("INSERT trigger must wake and close open SSE stream");
    assert!(!matches!(next, Ok(Some(_))));
    let stale = request("/v1/events")
        .header("Last-Event-ID", cursor)
        .send()
        .await
        .unwrap();
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    let after = body(request("/v1/workspace/bootstrap")).await;
    assert!(
        after["data"]["projects"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == "quiet-created")
    );
    let fresh = after["event_cursor"].as_str().unwrap();
    let (_reconnected, _) =
        open_ready_stream(request("/v1/events").header("Last-Event-ID", fresh)).await;
}

async fn open_ready_stream(request: reqwest::RequestBuilder) -> (reqwest::Response, String) {
    let mut response = request.send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut text = String::new();
    while !text.contains("event: ready\n") {
        let data = response.chunk().await.unwrap().unwrap();
        text.push_str(std::str::from_utf8(&data).unwrap());
    }
    (response, text)
}

pub(super) async fn assert_quiet_scope_wake(f: &Fixture, http: &Http, reader: &Reader) {
    let mut response = replay_scoped_events(f, http, reader).await;
    f.service
        .revoke_browser_reader(&f.operator, reader.revoke())
        .await
        .unwrap();
    let next = tokio::time::timeout(Duration::from_secs(5), response.chunk())
        .await
        .unwrap();
    assert!(!matches!(next, Ok(Some(_))));
}

async fn replay_scoped_events(f: &Fixture, http: &Http, reader: &Reader) -> reqwest::Response {
    let request = |path: &str| http.browser_request(&http.gateway, Method::GET, path, reader);
    let bootstrap = body(request("/v1/workspace/bootstrap")).await;
    let cursor = bootstrap["event_cursor"].as_str().unwrap();
    let rows = vec![
        event(super::super::fixtures::OTHER_PROJECT, "task"),
        event(PROJECT, "message"),
        event(PROJECT, "task"),
    ];
    finish_transaction(f.pool.begin().await.unwrap(), rows, false)
        .await
        .unwrap();
    let (response, text) =
        open_ready_stream(request("/v1/events").header("Last-Event-ID", cursor)).await;
    assert!(text.contains("event: change\n"));
    assert!(text.contains("\"project_id\":\"project-identity\""));
    assert!(text.contains("\"tickets\""));
    assert!(text.contains(super::super::fixtures::OTHER_PROJECT));
    assert!(!text.contains("hidden-fixture"));
    response
}

pub(super) async fn assert_stream_limit(f: &Fixture, http: &Http) {
    let reader = enroll(f).await;
    let request = || http.browser_request(&http.gateway, Method::GET, "/v1/events", &reader);
    let mut held = Vec::new();
    for _ in 0..16 {
        let response = request().send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        held.push(response);
    }
    assert_eq!(
        request().send().await.unwrap().status(),
        StatusCode::TOO_MANY_REQUESTS
    );
    drop(held);
}

fn event(project: &str, entity_kind: &str) -> EventDraft {
    EventDraft {
        id: uuid::Uuid::new_v4(),
        project_id: Some(project.to_owned()),
        entity_id: Some("hidden-fixture".into()),
        actor: "fixture".into(),
        kind: "fixture_update".into(),
        entity_kind: Some(entity_kind.to_owned()),
        entity_revision: Some(1),
        visibility: "project".into(),
        visibility_key: None,
        owner_proof_id: None,
        payload: json!({"private":"hidden-fixture"}),
    }
}
