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
    let expect = |names: &[&str]| names.iter().map(|s| (*s).to_owned()).collect::<BTreeSet<_>>();
    assert_eq!(
        received.get(PROJECT).unwrap(),
        &expect(&[
            "agents",
            "epics",
            "history",
            "needs_you",
            "policy",
            "projects",
            "received",
            "taxonomy",
            "tickets",
            "triages",
        ])
    );
    assert_eq!(
        received.get(OTHER_PROJECT).unwrap(),
        &expect(&[
            "agents",
            "epics",
            "history",
            "needs_you",
            "policy",
            "projects",
            "received",
            "tickets",
        ])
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
    let reader = reader::enroll_all(f).await;
    let full = Target {
        http: target.http,
        reader: &reader,
        project: target.project.to_owned(),
        caddy: None,
    };
    let bootstrap = body(full.get("/v1/workspace/bootstrap")).await;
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
    let mut stream = full
        .get("/v1/events")
        .header("Last-Event-ID", bootstrap["event_cursor"].as_str().unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(stream.status(), StatusCode::OK);
    assert_eq!(
        change_frames(&mut stream).await,
        [
            json!({"project_id":PROJECT,"projection":"history"}),
            json!({"project_id":PROJECT,"projection":"received"})
        ]
    );
}

async fn change_frames(stream: &mut reqwest::Response) -> Vec<serde_json::Value> {
    let mut output = String::new();
    while !output.contains("event: ready\n") {
        let chunk = stream.chunk().await.unwrap().unwrap();
        output.push_str(std::str::from_utf8(&chunk).unwrap());
    }
    parse_changes(&output)
}

fn parse_changes(output: &str) -> Vec<serde_json::Value> {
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

async fn seed_links(f: &Fixture) {
    sqlx::query(
        "INSERT INTO checklist.integration_connections
         (id, provider_id, host, account_display, setup_method, credential_kind, state,
          revoked_at, created_at, created_by, updated_at)
         VALUES ('visible-account','fixture','example.invalid','Example','token','token',
                 'revoked',now(),now(),'fixture',now())",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.integration_links
         (id, connection_id, provider_id, host, external_scope, scope_display, visibility,
          project_id, epic_mode, start_mode, write_back_config, state, health_state,
          created_at, created_by, updated_at)
         VALUES ('link','visible-account','fixture','example.invalid','fixture','Demo','private',
                 $1,'create_on_first_item','only_new','{}','no_account','healthy',now(),'fixture',now()),
                ('hidden-link','visible-account','fixture','example.invalid','other','Other','private',
                 $2,'create_on_first_item','only_new','{}','no_account','healthy',now(),'fixture',now())",
    )
    .bind(PROJECT)
    .bind(OTHER_PROJECT)
    .execute(&f.pool)
    .await
    .unwrap();
}

fn global_change(kind: &str, id: &str) -> EventDraft {
    let mut row = event(PROJECT, "integration", id);
    row.project_id = None;
    row.visibility = "owner".into();
    row.kind = kind.into();
    row.payload = json!({"project_id":OTHER_PROJECT,"seq":9000});
    row
}

fn resumed(target: Option<&str>, ids: &[&str]) -> EventDraft {
    let mut row = global_change("integration_links_resumed", "");
    row.entity_id = target.map(str::to_owned);
    row.entity_revision = None;
    row.payload = json!({"resumed_count": ids.len(), "link_ids": ids});
    row
}

fn integration_events() -> Vec<EventDraft> {
    vec![
        event(OTHER_PROJECT, "integration", "hidden-link"),
        global_change("integration_connection_edited", "hidden-account"),
        global_change("unrelated_owner_event", "visible-account"),
        event(PROJECT, "integration", "link"),
        global_change("integration_connection_disconnected", "visible-account"),
        global_change("integration_check_progress", "run"),
        resumed(Some("hidden-link"), &["hidden-link"]),
        resumed(Some("link"), &[]),
        resumed(None, &[]),
        resumed(None, &["hidden-link"]),
        event(PROJECT, "integration", "link"),
        resumed(Some("link"), &["link"]),
        resumed(None, &["hidden-link", "link"]),
    ]
}

#[checklist_test_pg::pg_test]
async fn integration_changes_are_scoped_live_and_on_replay() {
    let (f, _, http, _running) = start_m2_http().await;
    seed_links(&f).await;
    // Archive OTHER_PROJECT so only active PROJECT's integration events remain visible.
    sqlx::query("UPDATE checklist.projects SET archived=true WHERE id=$1")
        .bind(OTHER_PROJECT)
        .execute(&f.pool)
        .await
        .unwrap();
    let reader = reader::enroll_all(&f).await;
    let target = Target {
        http: &http,
        reader: &reader,
        project: String::new(),
        caddy: None,
    };
    let bootstrap = body(target.get("/v1/workspace/bootstrap")).await;
    let connect = || {
        target
            .get("/v1/events")
            .header("Last-Event-ID", bootstrap["event_cursor"].as_str().unwrap())
            .send()
    };
    let mut live = connect().await.unwrap();
    assert!(change_frames(&mut live).await.is_empty());
    finish_transaction(f.pool.begin().await.unwrap(), integration_events(), false)
        .await
        .unwrap();
    let expected = [
        json!({"project_id":PROJECT,"projection":"tickets","projections":["tickets","integration"]}),
        json!({"project_id":"","projection":"integration"}),
        json!({"project_id":"","projection":"integration"}),
        // No installation frame for an unrelated or empty resume, even with a matching target.
        json!({"project_id":PROJECT,"projection":"tickets","projections":["tickets","integration"]}),
        json!({"project_id":"","projection":"integration"}),
        json!({"project_id":"","projection":"integration"}),
    ];
    let timeout = std::time::Duration::from_secs(8);
    let received = tokio::time::timeout(timeout, live_changes(&mut live, expected.len()))
        .await
        .unwrap();
    assert_eq!(received, expected);
    assert_eq!(change_frames(&mut connect().await.unwrap()).await, expected);
}

async fn live_changes(live: &mut reqwest::Response, count: usize) -> Vec<serde_json::Value> {
    let mut output = String::new();
    while output.matches("\n\n").count() < count {
        let chunk = live.chunk().await.unwrap().unwrap();
        output.push_str(std::str::from_utf8(&chunk).unwrap());
    }
    parse_changes(&output)
}
