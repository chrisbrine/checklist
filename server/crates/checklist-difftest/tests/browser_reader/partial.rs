use super::{
    Fixture, Key, LOGIN, ORIGIN, PROJECT, Reader, approve_projects,
    ingress::{Http, body},
    pair,
};
use axum::http::StatusCode;
use checklist_domain::{browser_selector, identity::encode_secret};
use reqwest::Method;
use serde_json::json;

pub(super) async fn assert_partial_grants(f: &Fixture, http: &Http) {
    let dotted = format!("project.dotted/v1 {}", "a".repeat(512 - 18));
    assert_eq!(dotted.len(), 512);
    let dotted_sel = browser_selector::encode(&dotted).unwrap();
    let project_sel = browser_selector::encode(PROJECT).unwrap();
    seed_dotted_project(f, &dotted).await;
    let issuer = uuid::Uuid::new_v4().to_string();
    let session = encode_secret(&[11; 16]);
    let key = Key::new();
    let approved = approve_projects(
        f,
        &issuer,
        &key,
        json!([
            {"project_id":PROJECT,"capabilities":["projects_read"]},
            {"project_id":dotted,"capabilities":["projects_read","tickets_read"]},
        ]),
    )
    .await;
    let peer = checklist_store_runtime::identity::BrowserPeer {
        login: LOGIN,
        origin: ORIGIN,
        session: &session,
    };
    let credentials = pair(f, &approved, &issuer, &key, peer).await;
    let partial = Reader {
        credentials,
        key,
        session,
    };
    assert_partial_bootstrap(http, &partial, &dotted, &dotted_sel, &project_sel).await;
    assert_dotted_pagination(http, &partial, &dotted, &dotted_sel).await;
}

async fn assert_partial_bootstrap(
    http: &Http,
    partial: &Reader,
    dotted: &str,
    dotted_sel: &str,
    project_sel: &str,
) {
    let request = |path: &str| http.browser_request(&http.gateway, Method::GET, path, partial);
    let bootstrap = body(request("/v1/workspace/bootstrap")).await;
    assert_eq!(bootstrap["events_covered"], false);
    assert!(bootstrap["event_cursor"].is_null());
    assert_eq!(
        bootstrap["data"]["projects"],
        json!([
            {"id":dotted,"selector":dotted_sel,"name":"Dotted Project","tickets_readable":true,"writable_actions":[]},
            {"id":PROJECT,"selector":project_sel,"name":PROJECT,"tickets_readable":false,"writable_actions":[]},
        ])
    );
    for path in [
        format!("/v1/projects/{project_sel}/tickets"),
        "/v1/events".to_owned(),
    ] {
        assert_eq!(
            request(&path).send().await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
    }
}

async fn assert_dotted_pagination(http: &Http, partial: &Reader, dotted: &str, dotted_sel: &str) {
    let request = |path: &str| http.browser_request(&http.gateway, Method::GET, path, partial);
    let dotted_path = format!("/v1/projects/{dotted_sel}/tickets");
    let first = body(request(&format!("{dotted_path}?limit=1"))).await;
    assert_eq!(first["data"]["tasks"][0]["id"], "ticket-dotted-1");
    assert_eq!(first["data"]["tasks"][0]["project_id"], dotted);
    let cursor = first["data"]["next_cursor"].as_str().unwrap();
    let next = body(request(&format!("{dotted_path}?limit=1&cursor={cursor}"))).await;
    assert_eq!(next["data"]["tasks"][0]["id"], "ticket-dotted-2");
    assert_eq!(next["data"]["has_more"], false);
}

async fn seed_dotted_project(f: &Fixture, id: &str) {
    sqlx::query(
        "INSERT INTO checklist.projects
         (id,revision,name,key_prefix,agent_rule_changes,policy_revision,taxonomy_revision,settings_revision,
          context_revision,closed_days,next_ticket_number,next_epic_number,next_triage_number)
         VALUES ($1,1,'Dotted Project','DT','owner_only',1,1,1,1,30,1,1,1)",
    )
    .bind(id)
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO checklist.project_removal_fences (project_id) VALUES ($1)")
        .bind(id)
        .execute(&f.pool)
        .await
        .unwrap();
    super::fixtures::grant_owner_project(&f.pool, id).await;
    for sql in [
        "INSERT INTO checklist.statuses (project_id,id,revision,name,category,sort_order) VALUES ($1,'ready',1,'Ready','queued',1)",
        "INSERT INTO checklist.epics (project_id,id,key,revision,name) VALUES ($1,'epic','DT-E1',1,'Dotted Epic')",
        "INSERT INTO checklist.tickets (project_id,id,key,revision,epic_id,status_id,title,readiness)
          VALUES ($1,'ticket-dotted-1','DT-1',1,'epic','ready','Dotted One','ready'),
                 ($1,'ticket-dotted-2','DT-2',1,'epic','ready','Dotted Two','ready')",
    ] {
        sqlx::query(sql).bind(id).execute(&f.pool).await.unwrap();
    }
}
