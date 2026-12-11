use super::*;
use checklist_store_events::{EventDraft, finish_transaction};
use std::collections::BTreeSet;

pub(super) async fn check(f: &Fixture, target: &Target<'_>) {
    let bootstrap = body(target.get("/v1/workspace/bootstrap")).await;
    let cursor = bootstrap["event_cursor"].as_str().unwrap();
    let events = [
        (PROJECT, "project", PROJECT),
        (PROJECT, "task", "ticket-one"),
        (PROJECT, "status", "ready"),
        (PROJECT, "request", "ask"),
        (PROJECT, "session", "agent"),
        (PROJECT, "message", "private"),
        (OTHER_PROJECT, "task", "outside"),
        (OTHER_PROJECT, "request", "outside"),
        (OTHER_PROJECT, "project", OTHER_PROJECT),
    ]
    .into_iter()
    .map(|(project, family, id)| event(project, family, id))
    .collect();
    finish_transaction(f.pool.begin().await.unwrap(), events, false)
        .await
        .unwrap();
    let mut stream = target
        .get("/v1/events")
        .header("Last-Event-ID", cursor)
        .send()
        .await
        .unwrap();
    assert_eq!(stream.status(), StatusCode::OK);
    let received = replay(&mut stream).await;
    assert_eq!(
        received.get(PROJECT).unwrap(),
        &BTreeSet::from([
            "agents".to_owned(),
            "epics".to_owned(),
            "history".to_owned(),
            "needs_you".to_owned(),
            "policy".to_owned(),
            "projects".to_owned(),
            "received".to_owned(),
            "taxonomy".to_owned(),
            "tickets".to_owned(),
            "triages".to_owned()
        ])
    );
    assert_eq!(
        received.get(OTHER_PROJECT).unwrap(),
        &BTreeSet::from(["projects".into(), "policy".into()])
    );
}

async fn replay(
    stream: &mut reqwest::Response,
) -> std::collections::BTreeMap<String, BTreeSet<String>> {
    let mut received = std::collections::BTreeMap::<_, BTreeSet<_>>::new();
    for value in change_frames(stream).await {
        let scope = received
            .entry(value["project_id"].as_str().unwrap().to_owned())
            .or_default();
        scope.insert(value["projection"].as_str().unwrap().to_owned());
        for class in value["projections"].as_array().into_iter().flatten() {
            scope.insert(class.as_str().unwrap().to_owned());
        }
    }
    received
}

pub(super) async fn history_without_agents(f: &Fixture, target: &Target<'_>) {
    let reader = enroll_scope(
        f,
        json!([{"project_id": PROJECT, "capabilities":
        ["projects_read","ticket_detail_read","events_read"]}]),
    )
    .await;
    let restricted = Target {
        http: target.http,
        reader: &reader,
        project: target.project.to_owned(),
        caddy: None,
    };
    let bootstrap = body(restricted.get("/v1/workspace/bootstrap")).await;
    let mut owner = event(PROJECT, "message", "owner-note");
    owner.kind = "message_saved".into();
    owner.visibility = "conversation".into();
    owner.visibility_key = Some("owner-chat".into());
    let mut private = event(PROJECT, "message", "private");
    private.kind = "message_saved".into();
    private.visibility = "conversation".into();
    private.visibility_key = Some("agent-chat".into());
    finish_transaction(f.pool.begin().await.unwrap(), vec![owner, private], false)
        .await
        .unwrap();
    let mut stream = restricted
        .get("/v1/events")
        .header("Last-Event-ID", bootstrap["event_cursor"].as_str().unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(stream.status(), StatusCode::OK);
    assert_eq!(
        change_frames(&mut stream).await,
        [json!({"project_id":PROJECT,"projection":"history"})]
    );
}

async fn change_frames(stream: &mut reqwest::Response) -> Vec<serde_json::Value> {
    let mut output = String::new();
    while !output.contains("event: ready\n") {
        let chunk = stream.chunk().await.unwrap().unwrap();
        output.push_str(std::str::from_utf8(&chunk).unwrap());
    }
    output
        .split("\n\n")
        .filter(|frame| frame.starts_with("event: change\n"))
        .map(|frame| {
            let data = frame
                .lines()
                .find_map(|line| line.strip_prefix("data: "))
                .unwrap();
            serde_json::from_str(data).unwrap()
        })
        .collect()
}

fn event(project: &str, family: &str, id: &str) -> EventDraft {
    EventDraft {
        id: uuid::Uuid::new_v4(),
        project_id: Some(project.to_owned()),
        actor: "fixture".into(),
        kind: "fixture_updated".into(),
        entity_kind: Some(family.to_owned()),
        entity_id: Some(id.to_owned()),
        entity_revision: Some(1),
        visibility: "project".into(),
        visibility_key: None,
        owner_proof_id: None,
        payload: json!({}),
    }
}
