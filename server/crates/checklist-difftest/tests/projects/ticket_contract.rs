use super::*;

pub(crate) async fn capture() {
    let server = Server::start().await;
    let (project, epic) = setup(&server).await;
    server.enroll_worker(&project).await;
    let reference = json!({"conversation_ref":"reported-thread", "message_ref":"reported-turn"});
    let mut args = json!({"project_id":project, "epic_id":epic, "title":"Explicit key",
        "key":"TC-2", "owner_request_ref":reference});
    let ticket = server.worker_call("task_create", &args).await;
    assert_eq!(ticket["data"]["key"], "TC-2", "{ticket}");
    assert_eq!(ticket["data"]["origin"], "agent");
    let read = server
        .worker_call(
            "task_get",
            &json!({"project_id":project,
        "task_id":ticket["data"]["id"]}),
        )
        .await;
    assert_eq!(read["data"]["owner_request_ref"], reference, "{read}");
    let duplicate = server.worker_call("task_create", &args).await;
    assert_eq!(duplicate["error"]["code"], "KEY_CONFLICT", "{duplicate}");
    let fields = args.as_object_mut().unwrap();
    fields.remove("key");
    fields.remove("owner_request_ref");
    let generated = server.worker_call("task_create", &args).await;
    assert_eq!(generated["data"]["key"], "TC-3", "{generated}");
    assert!(generated["data"].get("owner_request_ref").is_none());
    explicit_keys(&server, &args).await;
}

/// task_create accepts exactly the keys task_get reads: 1 to 512 UTF-8 bytes
/// without control characters.
async fn explicit_keys(server: &Server, args: &Value) {
    for refused in ["TC\tTAB", "TC\u{85}NEL", &"é".repeat(257)] {
        let mut args = args.clone();
        args["key"] = json!(refused);
        let reply = server.worker_call("task_create", &args).await;
        assert_eq!(
            reply["error"]["code"], "INVALID_INPUT",
            "{refused:?}: {reply}"
        );
    }
    let mut args = args.clone();
    let widest = "é".repeat(256);
    args["key"] = json!(widest);
    let created = server.worker_call("task_create", &args).await;
    assert_eq!(created["data"]["key"], widest, "{created}");
    let read = json!({"project_id":args["project_id"], "key":widest});
    let read = server.worker_call("task_get", &read).await;
    assert_eq!(read["data"]["id"], created["data"]["id"], "{read}");
}

pub(crate) async fn saved_view() {
    let server = Server::start().await;
    let (project, epic) = setup(&server).await;
    let ticket = server
        .invoke(
            "task_create",
            &json!({"project_id":project,
        "epic_id":epic,"title":"Ticket in primary Epic"}),
        )
        .await;
    assert!(ticket["data"]["id"].is_string(), "{ticket}");
    let example = include_str!("../../../../../examples/ticket-view.json");
    let mut view: Value = serde_json::from_str(example).unwrap();
    assert_eq!(matched(&server, &project, &view).await, 0);
    view["status_filter"] = json!("all");
    view["tag_ids"] = json!([]);
    view["planned_assignee"] = json!("all");
    assert_eq!(matched(&server, &project, &view).await, 0);
    view["epic_id"] = json!("all");
    assert_eq!(matched(&server, &project, &view).await, 1);
    view["triage_id"] = json!("none");
    view["epic_id"] = json!(epic);
    assert_eq!(matched(&server, &project, &view).await, 1);
}

async fn matched(server: &Server, project: &str, view: &Value) -> i64 {
    let page = server
        .invoke("task_list", &json!({"project_id":project,"view":view}))
        .await;
    page["data"]["tickets_page"]["matched_count"]
        .as_i64()
        .unwrap_or_else(|| panic!("{page}"))
}

async fn setup(server: &Server) -> (String, String) {
    let project = server
        .invoke(
            "project_create",
            &json!({"name":"Ticket contract","key_prefix":"TC"}),
        )
        .await;
    let project = project["data"]["id"].as_str().unwrap().to_owned();
    let epic = server
        .invoke(
            "epic_create",
            &json!({"project_id":project,"name":"Primary"}),
        )
        .await;
    (project, epic["data"]["id"].as_str().unwrap().to_owned())
}

pub(crate) async fn key_lookup_refusals() {
    let server = Server::start().await;
    let (project, epic) = setup(&server).await;
    let first = create_ticket(&server, &project, &epic, "First", "KL-1").await;
    let second = create_ticket(&server, &project, &epic, "Second", "KL-2").await;
    assert_policy_and_bulk_refusals(&server, &project).await;
    assert_view_and_relation_refusals(&server, &project, &first).await;
    assert_ticket_read_refusals(&server, &project, "KL-999", "NOT_FOUND").await;
    assert_ticket_read_refusals(&server, &project, "", "INVALID_INPUT").await;
    assert_ticket_read_refusals(&server, &project, "bad\nkey", "INVALID_INPUT").await;
    assert_duplicate_key_conflicts(&server, &project, &first, &second).await;
}

async fn assert_duplicate_key_conflicts(server: &Server, project: &str, first: &str, second: &str) {
    sqlx::query("ALTER TABLE checklist.tickets DROP CONSTRAINT tickets_project_id_key_key")
        .execute(&server.fixture.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE checklist.tickets SET key='DUP-1' WHERE project_id=$1 AND id IN ($2,$3)")
        .bind(project)
        .bind(first)
        .bind(second)
        .execute(&server.fixture.pool)
        .await
        .unwrap();
    assert_ticket_read_refusals(server, project, "DUP-1", "CONFLICT").await;
    let conflict = server
        .invoke(
            "policy_get",
            &json!({"project_id": project, "task_id": "DUP-1"}),
        )
        .await;
    assert_eq!(conflict["error"]["code"], "CONFLICT", "{conflict}");
    assert_eq!(conflict["error"]["details"], json!({"field": "task_id"}));
}

async fn create_ticket(
    server: &Server,
    project: &str,
    epic: &str,
    title: &str,
    key: &str,
) -> String {
    let reply = server
        .invoke(
            "task_create",
            &json!({"project_id": project, "epic_id": epic, "title": title, "key": key}),
        )
        .await;
    reply["data"]["id"].as_str().unwrap().to_owned()
}

async fn assert_policy_and_bulk_refusals(server: &Server, project: &str) {
    for bad in ["", "bad\nkey"] {
        let reply = server
            .invoke(
                "policy_get",
                &json!({"project_id": project, "task_id": bad}),
            )
            .await;
        assert_eq!(reply["error"]["code"], "INVALID_INPUT", "{bad:?}: {reply}");
        assert_eq!(reply["error"]["details"], json!({"field": "task_id"}));
    }
    let bulk = server
        .invoke(
            "task_bulk_edit",
            &json!({
                "project_id": project,
                "tasks": [{"task_id": "bad\nkey", "expected_revision": 1}],
                "changes": {"kind": "status", "action": "queue"},
            }),
        )
        .await;
    assert_eq!(bulk["error"]["code"], "INVALID_INPUT", "{bulk}");
    assert_eq!(bulk["error"]["details"], json!({"field": "task_id"}));
}

async fn assert_view_and_relation_refusals(server: &Server, project: &str, source: &str) {
    let example: Value =
        serde_json::from_str(include_str!("../../../../../examples/ticket-view.json")).unwrap();
    for (field, bad) in [
        ("epic_id", ""),
        ("epic_id", "bad\0key"),
        ("epic_id", "bad\nkey"),
        ("triage_id", ""),
        ("triage_id", "bad\0key"),
        ("triage_id", "bad\nkey"),
    ] {
        let mut view = example.clone();
        view[field] = json!(bad);
        let reply = server
            .invoke("task_list", &json!({"project_id": project, "view": view}))
            .await;
        assert_eq!(
            reply["error"]["code"], "INVALID_INPUT",
            "{field}={bad:?}: {reply}"
        );
        assert_eq!(reply["error"]["details"], json!({"field": field}));
    }
    let (other_project, other_epic) = setup(server).await;
    let foreign = create_ticket(server, &other_project, &other_epic, "Foreign", "FG-1").await;
    let rev: i64 =
        sqlx::query_scalar("SELECT revision::bigint FROM checklist.projects WHERE id=$1")
            .bind(project)
            .fetch_one(&server.fixture.pool)
            .await
            .unwrap();
    let imported = server
        .invoke(
            "relation_import",
            &json!({
                "project_id": project,
                "expected_revision": rev,
                "relations": [{
                    "id": uuid::Uuid::new_v4().to_string(),
                    "source_task_id": source,
                    "target_task_id": foreign,
                    "relation": "depends_on"
                }]
            }),
        )
        .await;
    assert_eq!(imported["error"]["code"], "NOT_FOUND", "{imported}");
    assert_eq!(
        imported["error"]["details"],
        json!({"field": "target_task_id"})
    );
}

async fn assert_ticket_read_refusals(server: &Server, project: &str, raw: &str, expected: &str) {
    use checklist_store_projects::{Read, ReadError};
    let access = &server.fixture.owner.access_token;
    for (read, field) in [
        (Read::Ticket(project, raw), "task_id"),
        (Read::TicketKey(project, raw), "key"),
    ] {
        let err = server
            .fixture
            .service
            .read_project_resource(access, read, &json!({}))
            .await
            .err()
            .unwrap_or_else(|| panic!("expected {expected} for {field}={raw:?}"));
        match err {
            ReadError::Rule(code, details) => {
                assert_eq!(code, expected, "{field}={raw:?}");
                assert_eq!(details, json!({"field": field}), "{field}={raw:?}");
            }
            other => panic!("expected Rule({expected}) for {field}={raw:?}, got {other:?}"),
        }
    }
}
