use super::fixtures::{Fixture, OTHER_PROJECT, PROJECT};
use super::helpers::{
    assert_parity, get_browser, get_owner_web, owner_command, setup_seeded, start_env,
};
use super::net::Http;
use super::reader;
use axum::http::StatusCode;
use checklist_domain::browser_selector;
use reqwest::Method;
use serde_json::{Value, json};

#[checklist_test_pg::pg_test]
async fn archived_projects_readonly_and_bulk_readiness_with_undo() {
    let env = start_env(setup_seeded().await).await;

    verify_archived_project_lists(&env.f, &env.http, &env.reader).await;
    verify_archived_project_access(&env.f, &env.http, &env.reader).await;
    seed_bulk_readiness_tickets(&env.f).await;
    let orig_cmd = verify_bulk_readiness_preview_and_apply(&env.f, &env.http, &env.reader).await;
    verify_bulk_readiness_undo(&env.f, &env.http, &env.reader, &orig_cmd).await;
}

async fn verify_archived_project_lists(f: &Fixture, http: &Http, reader: &reader::Reader) {
    sqlx::query("UPDATE checklist.projects SET archived=true, revision=revision+1 WHERE id=$1")
        .bind(OTHER_PROJECT)
        .execute(&f.pool)
        .await
        .unwrap();

    for active in [
        get_browser(http, reader, "/v1/projects").await,
        get_owner_web(http, f, "/v1/projects").await,
    ] {
        let active_ids: Vec<&str> = active["data"]["projects"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["id"].as_str().unwrap())
            .collect();
        assert_eq!(active_ids, vec![PROJECT]);
    }

    let archived = assert_parity(http, f, reader, "/v1/projects?state=archived").await;
    let arch_rows = archived["data"]["projects"].as_array().unwrap();
    assert_eq!(arch_rows.len(), 1);
    assert_eq!(arch_rows[0]["id"], OTHER_PROJECT);
    assert_eq!(arch_rows[0]["writable_actions"], json!([]));
}

async fn verify_archived_project_access(f: &Fixture, http: &Http, reader: &reader::Reader) {
    let arch_sel = browser_selector::encode(OTHER_PROJECT).unwrap();
    for path in [
        format!("/v1/projects/{arch_sel}"),
        format!("/v1/projects/{arch_sel}?more=1"),
        format!("/v1/projects/{arch_sel}/tickets?text=Private"),
        format!("/v1/projects/{arch_sel}/tickets/outside"),
        format!("/v1/projects/{arch_sel}/epics"),
        format!("/v1/projects/{arch_sel}/triages"),
        format!("/v1/projects/{arch_sel}/policy"),
        format!("/v1/projects/{arch_sel}/taxonomy"),
    ] {
        let _ = assert_parity(http, f, reader, &path).await;
    }

    let global = get_browser(http, reader, "/v1/tickets").await;
    assert!(!global.to_string().contains("outside"));
    let ev = http
        .browser_request(&http.gateway, Method::GET, &format!("/v1/events?project_id={arch_sel}"), reader)
        .send().await.unwrap();
    assert_eq!(ev.status(), StatusCode::FORBIDDEN);
}

async fn seed_bulk_readiness_tickets(f: &Fixture) {
    sqlx::raw_sql(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
         VALUES ('project-identity','st-don',1,'Done','done',6) ON CONFLICT DO NOTHING;
         INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,brief,kind,priority,readiness,details) VALUES
           ('project-identity','br-ok','ID-301',1,'epic','ready','Draft brief','Ready brief','work','normal','draft','{}'),
           ('project-identity','br-empty','ID-302',1,'epic','ready','Draft empty','','work','normal','draft','{}'),
           ('project-identity','br-already','ID-303',1,'epic','ready','Already ready','Has brief','work','normal','ready','{}'),
           ('project-identity','br-done','ID-304',1,'epic','st-don','Done draft','Has brief','work','normal','draft','{}'),
           ('project-identity','br-race','ID-305',1,'epic','ready','Race draft','Race brief','work','normal','draft','{}'),
           ('project-identity','br-sup','ID-306',1,'epic','ready','Superseded','Sup brief','work','normal','draft','{\"disposition\":\"superseded\",\"duplicate_of_task_id\":\"ticket-one\"}');",
    )
    .execute(&f.pool)
    .await
    .unwrap();
}

async fn verify_bulk_readiness_preview_and_apply(
    f: &Fixture,
    http: &Http,
    reader: &reader::Reader,
) -> String {
    let preview_args = json!({
        "preview": true,
        "changes": {"kind": "readiness", "to": "ready"},
        "tasks": [
            {"task_id": "br-ok", "expected_revision": 1},
            {"task_id": "br-empty", "expected_revision": 1},
            {"task_id": "br-already", "expected_revision": 1},
            {"task_id": "br-done", "expected_revision": 1},
            {"task_id": "br-race", "expected_revision": 1},
            {"task_id": "br-sup", "expected_revision": 1}
        ]
    });
    let (st, preview) = owner_command(f, "task_bulk_edit", PROJECT, &preview_args).await;
    assert_eq!(st, StatusCode::OK, "{preview}");
    let rows = preview["data"]["rows"].as_array().unwrap();
    assert_eq!(preview["data"]["affected_count"], 2);
    assert_row_state(rows, "br-ok", true, None);
    assert_row_state(rows, "br-empty", false, Some("NOT_READY"));
    assert_row_state(rows, "br-already", false, Some("ALREADY_IN_STATE"));
    assert_row_state(rows, "br-done", false, Some("INVALID_TRANSITION"));
    assert_row_state(rows, "br-race", true, None);
    assert_row_state(rows, "br-sup", false, Some("TASK_SUPERSEDED"));

    sqlx::query("UPDATE checklist.tickets SET revision=2, title='Changed by worker' WHERE project_id=$1 AND id='br-race'")
        .bind(PROJECT).execute(&f.pool).await.unwrap();
    let stale = json!({"preview": false, "changes": {"kind": "readiness", "to": "ready"},
        "tasks": [{"task_id": "br-ok", "expected_revision": 1}, {"task_id": "br-race", "expected_revision": 1}]});
    let (_, conflict) = owner_command(f, "task_bulk_edit", PROJECT, &stale).await;
    assert_eq!(conflict["error"]["code"], "BULK_CONFLICT", "{conflict}");
    assert_row_state(conflict["error"]["details"]["rows"].as_array().unwrap(), "br-race", false, Some("REVISION_CONFLICT"));

    let apply = json!({"preview": false, "changes": {"kind": "readiness", "to": "ready"},
        "tasks": [{"task_id": "br-ok", "expected_revision": 1}, {"task_id": "br-race", "expected_revision": 2}]});
    let (st, applied) = owner_command(f, "task_bulk_edit", PROJECT, &apply).await;
    assert_eq!(st, StatusCode::OK, "{applied}");
    let sel = browser_selector::encode(PROJECT).unwrap();
    let detail = get_browser(http, reader, &format!("/v1/projects/{sel}/tickets/br-ok")).await;
    assert_eq!(detail["data"]["item"]["summary"]["readiness"], "ready");
    assert_eq!(detail["data"]["item"]["summary"]["status_id"], "ready");
    assert_eq!(detail["data"]["item"]["step"]["can_pick_up"], true);
    applied["data"]["command_id"].as_str().unwrap().to_owned()
}

async fn verify_bulk_readiness_undo(
    f: &Fixture,
    http: &Http,
    reader: &reader::Reader,
    orig_cmd: &str,
) {
    sqlx::query("UPDATE checklist.tickets SET revision=revision+1, title='Later edit' WHERE project_id=$1 AND id='br-race'")
        .bind(PROJECT).execute(&f.pool).await.unwrap();
    let undo_prev_args = json!({
        "preview": true,
        "original_command_id": orig_cmd,
        "tasks": [{"task_id": "br-ok", "expected_revision": 2}, {"task_id": "br-race", "expected_revision": 4}]
    });
    let (st, undo_prev) = owner_command(f, "task_bulk_undo", PROJECT, &undo_prev_args).await;
    assert_eq!(st, StatusCode::OK, "{undo_prev}");
    let u_rows = undo_prev["data"]["rows"].as_array().unwrap();
    assert_row_state(u_rows, "br-ok", true, None);
    assert_row_state(u_rows, "br-race", false, Some("UNDO_CONFLICT"));

    let undo_apply = json!({"preview": false, "original_command_id": orig_cmd,
        "tasks": [{"task_id": "br-ok", "expected_revision": 2}]});
    let (st, undone) = owner_command(f, "task_bulk_undo", PROJECT, &undo_apply).await;
    assert_eq!(st, StatusCode::OK, "{undone}");
    let sel = browser_selector::encode(PROJECT).unwrap();
    let after = get_browser(http, reader, &format!("/v1/projects/{sel}/tickets/br-ok")).await;
    assert_eq!(after["data"]["item"]["summary"]["readiness"], "draft");
    assert_eq!(after["data"]["item"]["summary"]["status_id"], "ready");
}

fn assert_row_state(rows: &[Value], task_id: &str, eligible: bool, code: Option<&str>) {
    let row = rows.iter().find(|r| r["task_id"] == task_id)
        .unwrap_or_else(|| panic!("missing row {task_id}"));
    assert_eq!(row["eligible"], eligible, "row {task_id}: {row}");
    if let Some(expected) = code {
        assert_eq!(row["code"], expected, "row {task_id}: {row}");
        assert!(row["reason"].as_str().is_some_and(|s| !s.is_empty()));
    }
}
