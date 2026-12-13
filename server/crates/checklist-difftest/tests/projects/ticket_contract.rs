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
