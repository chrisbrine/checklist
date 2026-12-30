use super::*;

impl Server {
    async fn bulk(&self, method: &str, mut args: Value, agent: &Credentials) -> Value {
        let admission = self.admission(agent).await;
        args["project_id"] = json!(&self.project);
        send(
            self.client
                .post(format!("{}/v1/commands/{method}", self.projects))
                .bearer_auth(&agent.access_token)
                .header("checklist-command-id", admission.command_id.to_string())
                .header("checklist-command-admission", admission.proof())
                .header("content-type", "application/json")
                .body(serde_json::to_vec(&args).unwrap()),
        )
        .await
    }
}

fn selections(tickets: &[&Value]) -> Vec<Value> {
    tickets
        .iter()
        .map(|task| json!({"task_id":task["id"],"expected_revision":task["revision"]}))
        .collect()
}

fn edit(triage: &Value, action: &str, tickets: &[&Value], preview: bool) -> Value {
    json!({"changes":{"kind":"triage","triage_id":triage,"action":action},
        "tasks":selections(tickets),"preview":preview})
}

fn with_snapshots(args: &mut Value, preview: &Value) {
    let rows = preview["rows"].as_array().unwrap();
    for (task, row) in args["tasks"].as_array_mut().unwrap().iter_mut().zip(rows) {
        assert_eq!(task["task_id"], row["task_id"]);
        task["expected_membership"] = row["current_membership"].clone();
    }
}

async fn apply_previewed(server: &Server, mut args: Value, agent: &Credentials) -> Value {
    args["preview"] = json!(true);
    let preview = data(server.bulk("task_bulk_edit", args.clone(), agent).await);
    with_snapshots(&mut args, &preview);
    args["preview"] = json!(false);
    data(server.bulk("task_bulk_edit", args, agent).await)
}

fn undo(receipt: &Value, tickets: &[&Value], preview: bool) -> Value {
    json!({"original_command_id":receipt["command_id"],"tasks":selections(tickets),"preview":preview})
}

async fn check_members(server: &Server, group: &Value, tickets: &[&Value]) {
    let group = server.list(group).await;
    let actual = group["task_ids"].as_array().unwrap();
    assert_eq!(actual.len(), tickets.len(), "{group}");
    for task in tickets {
        assert!(actual.contains(&task["id"]), "{group}");
    }
}

#[checklist_test_pg::pg_test]
async fn bulk_triage_add_remove_and_undo_removal() {
    let server = Server::start().await;
    let (key, machine, binding) = server.machine().await;
    let worker = server.enroll(&key, &machine, &binding, "bulk-worker").await;
    let epic = server.epic("Primary Epic").await;
    let first = server.task("First", &epic).await;
    let second = server.task("Second", &epic).await;
    let plan = server.plan("Bulk target").await;
    let mut add = edit(&plan["key"], "add", &[&first, &second], true);
    let preview = data(server.bulk("task_bulk_edit", add.clone(), &worker).await);
    assert_eq!(preview["affected_count"], 2);
    check_members(&server, &plan, &[]).await;
    assert_eq!(server.list(&plan).await["revision"], plan["revision"]);

    with_snapshots(&mut add, &preview);
    add["preview"] = json!(false);
    let added = data(server.bulk("task_bulk_edit", add, &worker).await);
    assert_eq!(added["affected_count"], 2);
    check_members(&server, &plan, &[&first, &second]).await;
    let first = server.task_now(&first).await;
    let second = server.task_now(&second).await;
    assert_eq!(first["revision"], added["rows"][0]["after_revision"]);
    assert_eq!(first["revision"], 2);
    assert_eq!(first["epic_id"], epic["id"]);
    assert_eq!(second["epic_id"], epic["id"]);
    check_bulk_removal(&server, &worker, &plan, [&first, &second]).await;
}

async fn check_bulk_removal(
    server: &Server,
    worker: &Credentials,
    plan: &Value,
    tickets: [&Value; 2],
) {
    let mut remove = edit(&plan["id"], "remove", &tickets, true);
    let preview = data(server.bulk("task_bulk_edit", remove.clone(), worker).await);
    assert_eq!(preview["affected_count"], 2);
    check_members(server, plan, &tickets).await;
    with_snapshots(&mut remove, &preview);
    remove["preview"] = json!(false);
    let removed = data(server.bulk("task_bulk_edit", remove, worker).await);
    let archived = server.list(plan).await;
    assert_eq!(archived["archived"], true);
    check_members(server, plan, &[]).await;
    check_undo_bulk_removal(server, worker, &archived, tickets, &removed).await;
}

async fn check_undo_bulk_removal(
    server: &Server,
    worker: &Credentials,
    plan: &Value,
    tickets: [&Value; 2],
    removed: &Value,
) {
    let first = server.task_now(tickets[0]).await;
    let second = server.task_now(tickets[1]).await;
    let mut undo = undo(removed, &[&first, &second], true);
    let preview = data(server.bulk("task_bulk_undo", undo.clone(), worker).await);
    assert_eq!(preview["affected_count"], 2);
    let after_preview = server.list(plan).await;
    assert_eq!(after_preview["revision"], plan["revision"]);
    assert_eq!(after_preview["archived"], true);
    undo["preview"] = json!(false);
    let restored = data(server.bulk("task_bulk_undo", undo, worker).await);
    assert_eq!(restored["affected_count"], 2);
    assert_eq!(server.list(plan).await["archived"], false);
    check_members(server, plan, &[&first, &second]).await;
}

#[checklist_test_pg::pg_test]
async fn bulk_triage_reports_membership_guards_and_is_atomic() {
    let server = Server::start().await;
    let (key, machine, binding) = server.machine().await;
    let lead = server.enroll(&key, &machine, &binding, "bulk-lead").await;
    let other = server.enroll(&key, &machine, &binding, "bulk-other").await;
    let epic = server.epic("Primary Epic").await;
    let free = server.task("Eligible", &epic).await;
    let held = server.task("Foreign Triage member", &epic).await;
    let foreign = server.start_triage(&lead, "Lead's Triage").await;
    let plan = server.plan("Destination").await;
    data(server.change(&foreign, &held, "add", Some(&lead)).await);
    let held = server.task_now(&held).await;

    let add = edit(&foreign["id"], "add", &[&free], true);
    let forbidden = server.bulk("task_bulk_edit", add, &other).await;
    assert_eq!(data(forbidden)["rows"][0]["code"], "TRIAGE_ORCHESTRATED");
    let rem = edit(&foreign["id"], "remove", &[&held], true);
    let rem = server.bulk("task_bulk_edit", rem, &other).await;
    assert_eq!(data(rem)["rows"][0]["code"], "TRIAGE_ORCHESTRATED");
    let rev = server.list(&foreign).await["revision"].clone();
    let batch = json!({"triage_id": foreign["id"], "expected_revision": rev,
        "changes": [{"task_id": held["id"], "expected_task_revision": held["revision"], "action": "remove"}]});
    let res = server
        .response("group_membership", batch, Some(&other))
        .await;
    assert_eq!(code(&res), "TRIAGE_ORCHESTRATED");
    let mut args = edit(&plan["id"], "add", &[&free, &held], true);
    let preview = data(server.bulk("task_bulk_edit", args.clone(), &other).await);
    assert_eq!(preview["affected_count"], 1);
    assert_eq!(preview["rows"][0]["eligible"], true);
    assert_eq!(preview["rows"][1]["eligible"], false);
    assert_eq!(preview["rows"][1]["code"], "TRIAGE_MEMBERSHIP_CONFLICT");
    assert!(
        preview["rows"][1]["reason"]
            .as_str()
            .unwrap()
            .contains("orchestrator")
    );
    with_snapshots(&mut args, &preview);
    args["preview"] = json!(false);
    let refused = server.bulk("task_bulk_edit", args, &other).await;
    assert_eq!(refused["error"]["code"], "BULK_CONFLICT");
    assert_eq!(refused["error"]["details"]["rows"], preview["rows"]);
    check_members(&server, &foreign, &[&held]).await;
    check_members(&server, &plan, &[]).await;
    assert_eq!(server.task_now(&free).await["revision"], free["revision"]);
    assert_eq!(server.list(&plan).await["revision"], plan["revision"]);
}

#[checklist_test_pg::pg_test]
async fn bulk_triage_undo_restores_each_prior_membership() {
    let server = Server::start().await;
    let (key, machine, binding) = server.machine().await;
    let worker = server.enroll(&key, &machine, &binding, "bulk-move").await;
    let epic = server.epic("Primary Epic").await;
    let moved = server.task("Previously grouped", &epic).await;
    let free = server.task("Previously ungrouped", &epic).await;
    let already = server.task("Already at destination", &epic).await;
    let source = server.plan("Original plan").await;
    let target = server.plan("Destination").await;
    data(server.change(&source, &moved, "add", None).await);
    data(server.change(&target, &already, "add", None).await);
    let moved = server.task_now(&moved).await;
    let already = server.task_now(&already).await;
    let args = edit(&target["id"], "add", &[&moved, &free, &already], true);
    let applied = apply_previewed(&server, args, &worker).await;
    assert_eq!(server.list(&source).await["archived"], true);
    check_members(&server, &target, &[&moved, &free, &already]).await;

    let moved = server.task_now(&moved).await;
    let free = server.task_now(&free).await;
    let already = server.task_now(&already).await;
    let args = undo(&applied, &[&moved, &free, &already], false);
    let restored = data(server.bulk("task_bulk_undo", args, &worker).await);
    assert_eq!(restored["affected_count"], 3);
    assert_eq!(server.list(&source).await["archived"], false);
    check_members(&server, &source, &[&moved]).await;
    check_members(&server, &target, &[&already]).await;
    assert_ne!(
        restored["rows"][0]["after_triages"][0]["id"],
        applied["rows"][0]["before_triages"][0]["id"]
    );
}

#[checklist_test_pg::pg_test]
async fn bulk_triage_undo_preserves_later_membership_and_plan_edits() {
    let server = Server::start().await;
    let (key, machine, binding) = server.machine().await;
    let worker = server.enroll(&key, &machine, &binding, "bulk-stale").await;
    let epic = server.epic("Primary Epic").await;
    let moved = server.task("Stale source", &epic).await;
    let member = server.task("Stale destination member", &epic).await;
    let source = server.plan("Prior Triage").await;
    let target = server.plan("Bulk Triage").await;
    data(server.change(&source, &moved, "add", None).await);
    let moved = server.task_now(&moved).await;
    let args = edit(&target["id"], "add", &[&moved, &member], true);
    let applied = apply_previewed(&server, args, &worker).await;
    let moved = server.task_now(&moved).await;
    let member = server.task_now(&member).await;
    data(server.change(&target, &member, "update", None).await);
    let archived = server.list(&source).await;
    server
        .owner(
            "triage_edit",
            json!({"triage_id":source["id"],
        "expected_revision":archived["revision"],"name":"Edited after the bulk move"}),
        )
        .await;

    let args = undo(&applied, &[&moved, &member], true);
    let preview = data(server.bulk("task_bulk_undo", args, &worker).await);
    assert_eq!(preview["affected_count"], 0);
    assert_eq!(preview["rows"][0]["code"], "UNDO_CONFLICT");
    assert_eq!(preview["rows"][1]["code"], "UNDO_CONFLICT");
    check_members(&server, &target, &[&moved, &member]).await;
    assert_eq!(server.list(&source).await["archived"], true);
}

#[checklist_test_pg::pg_test]
async fn bulk_triage_undo_restores_membership_in_an_already_archived_plan() {
    let server = Server::start().await;
    let (key, machine, binding) = server.machine().await;
    let worker = server
        .enroll(&key, &machine, &binding, "bulk-archive")
        .await;
    let epic = server.epic("Primary Epic").await;
    let task = server.task("Member of archived plan", &epic).await;
    let source = server.plan("Archived plan").await;
    let target = server.plan("Destination").await;
    data(server.change(&source, &task, "add", None).await);
    let source = server.list(&source).await;
    server
        .owner(
            "triage_edit",
            json!({"triage_id":source["id"],"expected_revision":source["revision"],"archived":true}),
        )
        .await;

    let task = server.task_now(&task).await;
    let args = edit(&target["id"], "add", &[&task], true);
    let applied = apply_previewed(&server, args, &worker).await;
    check_members(&server, &source, &[]).await;
    let task = server.task_now(&task).await;
    let args = undo(&applied, &[&task], false);
    let restored = data(server.bulk("task_bulk_undo", args, &worker).await);
    assert_eq!(restored["affected_count"], 1);
    assert_eq!(server.list(&source).await["archived"], true);
    check_members(&server, &source, &[&task]).await;
    check_members(&server, &target, &[]).await;
}

#[checklist_test_pg::pg_test]
async fn bulk_triage_rejects_a_membership_move_after_preview() {
    let server = Server::start().await;
    let (key, machine, binding) = server.machine().await;
    let worker = server
        .enroll(&key, &machine, &binding, "bulk-preview")
        .await;
    let other = server
        .enroll(&key, &machine, &binding, "bulk-intervening")
        .await;
    let epic = server.epic("Primary Epic").await;
    let free = server.task("Unaffected selection", &epic).await;
    let moved = server.task("Moved after preview", &epic).await;
    let plan = server.plan("Intervening destination").await;
    let target = server.plan("Bulk destination").await;
    let mut args = edit(&target["id"], "add", &[&free, &moved], true);
    let preview = data(server.bulk("task_bulk_edit", args.clone(), &worker).await);
    assert_eq!(preview["affected_count"], 2);
    // Neither ticket has a Triage membership at preview: both carry the same empty snapshot.
    assert_eq!(
        preview["rows"][1]["current_membership"],
        preview["rows"][0]["current_membership"]
    );
    data(server.change(&plan, &moved, "add", Some(&other)).await);
    assert_eq!(server.task_now(&moved).await["revision"], moved["revision"]);

    with_snapshots(&mut args, &preview);
    args["preview"] = json!(false);
    let refused = server.bulk("task_bulk_edit", args.clone(), &worker).await;
    assert_eq!(code(&refused), "BULK_CONFLICT", "{refused}");
    let rows = &refused["error"]["details"]["rows"];
    assert_eq!(rows[0]["eligible"], true);
    assert_eq!(rows[1]["code"], "MEMBERSHIP_CONFLICT");
    assert_ne!(
        rows[1]["current_membership"],
        preview["rows"][1]["current_membership"]
    );
    check_members(&server, &plan, &[&moved]).await;
    check_members(&server, &target, &[]).await;
    assert_eq!(server.task_now(&free).await["revision"], free["revision"]);

    args["preview"] = json!(true);
    let fresh = data(server.bulk("task_bulk_edit", args.clone(), &worker).await);
    assert_eq!(fresh["rows"][1]["code"], "MEMBERSHIP_CONFLICT");
    let applied = apply_previewed(&server, args, &worker).await;
    assert_eq!(applied["affected_count"], 2);
    check_members(&server, &target, &[&free, &moved]).await;
    assert_eq!(server.list(&plan).await["archived"], true);
}

#[checklist_test_pg::pg_test]
async fn bulk_triage_apply_requires_the_preview_snapshot() {
    let server = Server::start().await;
    let (key, machine, binding) = server.machine().await;
    let worker = server
        .enroll(&key, &machine, &binding, "bulk-snapshot")
        .await;
    let epic = server.epic("Primary Epic").await;
    let task = server.task("Needs a snapshot", &epic).await;
    let target = server.plan("Snapshot destination").await;
    let refused = server
        .bulk(
            "task_bulk_edit",
            edit(&target["id"], "add", &[&task], false),
            &worker,
        )
        .await;
    assert_eq!(code(&refused), "REVISION_REQUIRED", "{refused}");
    assert_eq!(
        refused["error"]["details"]["field"],
        "tasks[].expected_membership"
    );
    check_members(&server, &target, &[]).await;

    let mut tags = json!({"changes":{"kind":"archive","action":"archive"},
        "tasks":selections(&[&task]),"preview":true});
    tags["tasks"][0]["expected_membership"] = json!("snapshot");
    let invalid = server.bulk("task_bulk_edit", tags, &worker).await;
    assert_eq!(code(&invalid), "INVALID_INPUT", "{invalid}");
    assert_eq!(server.task_now(&task).await["revision"], task["revision"]);
}

#[checklist_test_pg::pg_test]
async fn group_membership_leaves_the_ticket_revision_unchanged() {
    let server = Server::start().await;
    let epic = server.epic("Primary Epic").await;
    let task = server.task("Orchestration only", &epic).await;
    let first = server.plan("First plan").await;
    let second = server.plan("Second plan").await;
    let revision = &task["revision"];
    let first = data(server.change(&first, &task, "add", None).await);
    assert_eq!(&server.task_now(&task).await["revision"], revision);
    data(server.change(&first, &task, "update", None).await);
    assert_eq!(&server.task_now(&task).await["revision"], revision);
    let second = data(server.change(&second, &task, "add", None).await);
    assert_eq!(&server.task_now(&task).await["revision"], revision);
    check_members(&server, &second, &[&task]).await;
    data(server.change(&second, &task, "remove", None).await);
    assert_eq!(&server.task_now(&task).await["revision"], revision);
    check_members(&server, &second, &[]).await;
}
