use super::{Fixture, Http, Method, PROJECT, Reader, StatusCode, body, enroll, json};
use checklist_store_events::{EventDraft, finish_transaction};
use std::time::Duration;

pub(super) async fn assert_quiet_scope_wake(f: &Fixture, http: &Http, reader: &Reader) {
    let mut response = replay_scoped_events(f, http, reader).await;
    f.service
        .set_browser_reader_scope(&f.operator, reader.set_scope(1))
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
    let mut response = request("/v1/events")
        .header("Last-Event-ID", cursor)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let data = response.chunk().await.unwrap().unwrap();
    let text = std::str::from_utf8(&data).unwrap();
    assert!(text.starts_with("event: change\n"));
    assert!(text.contains(r#"{"project_id":"project-identity","projection":"tickets"}"#));
    assert!(!text.contains("hidden-fixture"));
    assert!(!text.contains(super::super::fixtures::OTHER_PROJECT));
    let first = response.chunk().await.unwrap().unwrap();
    assert!(first.starts_with(b"event: ready\n"));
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
