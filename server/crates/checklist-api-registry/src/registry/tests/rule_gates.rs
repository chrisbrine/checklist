//! CL-638: the refusal code in each `Needs agent_rule_changes (else CODE).` marker is the
//! code that the service returns. One command per gate mechanism runs while the owner
//! limits the project to app-only changes and again while agents may change rules.
use super::{Fixture, JSON, PROJECT, WORKER};
use checklist_domain::catalog_rules::rule_change_refusal;
use serde_json::{Value, json};
use uuid::Uuid;

pub(super) async fn run() {
    let Some(fixture) = Fixture::start().await else {
        return;
    };
    let token = fixture.agent(WORKER, "worker", &["full"]).await;
    set_rule_changes(&fixture, "allowed").await;
    let undo = archive_undo(&fixture, &token).await;
    set_rule_changes(&fixture, "owner_only").await;
    check_samples(&fixture, &token, true).await;
    assert_undo_refused(&fixture, &token, &undo).await;
    set_rule_changes(&fixture, "allowed").await;
    check_samples(&fixture, &token, false).await;
    let (preview, _) = bulk_undo(&fixture, &token, &undo, true).await;
    assert_eq!(preview["data"]["rows"][0]["eligible"], true, "{preview}");
}

/// Under `owner_only` each sample returns the table's code; under `allowed` it does not.
async fn check_samples(fixture: &Fixture, token: &str, owner_only: bool) {
    for (name, args) in samples() {
        let reply = send(fixture, token, name, args).await;
        let refused = reply["error"]["code"] == rule_change_refusal(name).unwrap();
        assert_eq!(refused, owner_only, "{name}: {reply}");
    }
}

/// One command of each gate mechanism: the project service (`tag_create`), an identity
/// read (`diagnostics_summary`), the import access check (`import_receipt_get`) and a
/// communication settings edit (`direction_waive`).
fn samples() -> [(&'static str, Value); 4] {
    let unknown = Uuid::new_v4().to_string();
    [
        (
            "tag_create",
            json!({"project_id":PROJECT,"name":"Gate fixture"}),
        ),
        ("diagnostics_summary", json!({"project_id":PROJECT})),
        (
            "import_receipt_get",
            json!({"project_id":PROJECT,"receipt_id":unknown}),
        ),
        (
            "direction_waive",
            json!({"project_id":PROJECT,"message_id":unknown,"expected_revision":1,"reason":"Gate fixture"}),
        ),
    ]
}

/// Archive a seeded ticket with `task_bulk_edit` while agents may change rules, and return
/// the `task_bulk_undo` arguments for that edit.
async fn archive_undo(fixture: &Fixture, token: &str) -> Value {
    for statement in SEED {
        sqlx::query(statement)
            .bind(PROJECT)
            .execute(&fixture.pool)
            .await
            .unwrap();
    }
    let row = |revision: Value| json!([{"task_id":"gate-ticket","expected_revision":revision}]);
    let edit = json!({"project_id":PROJECT,"tasks":row(json!(1)),"preview":false,
        "changes":{"kind":"archive","action":"archive"}});
    let (archived, command) = fixture
        .admitted_call(token, "task_bulk_edit", edit, (JSON, ""))
        .await;
    assert_eq!(archived["data"]["affected_count"], 1, "{archived}");
    let args = json!({"project_id":PROJECT,"task_id":"gate-ticket"});
    let current = fixture.call(token, "task_get", args, JSON, "").await;
    json!({"project_id":PROJECT,"tasks":row(current["revision"].clone()),"original_command_id":command})
}

const SEED: [&str; 3] = [
    "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
     VALUES($1,'gate-queued',1,'Queued','queued',0)",
    "INSERT INTO checklist.epics(project_id,id,key,revision,name) VALUES($1,'gate-epic','CORE-E1',1,'Gate')",
    "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,kind,readiness)
     VALUES($1,'gate-ticket','CORE-1',1,'gate-epic','gate-queued','Gate ticket','work','ready')",
];

/// Undoing the archive edit under `owner_only` shows the marker's code on the row in the
/// preview, and the apply fails with `BULK_CONFLICT` carrying that row.
async fn assert_undo_refused(fixture: &Fixture, token: &str, undo: &Value) {
    let code = rule_change_refusal("task_bulk_undo").unwrap();
    let (preview, _) = bulk_undo(fixture, token, undo, true).await;
    assert_eq!(preview["data"]["rows"][0]["code"], code, "{preview}");
    let (applied, _) = bulk_undo(fixture, token, undo, false).await;
    assert_eq!(applied["error"]["code"], "BULK_CONFLICT", "{applied}");
    assert_eq!(applied["error"]["details"]["rows"][0]["code"], code);
}

async fn bulk_undo(fixture: &Fixture, token: &str, undo: &Value, preview: bool) -> (Value, String) {
    let mut args = undo.clone();
    args["preview"] = json!(preview);
    fixture
        .admitted_call(token, "task_bulk_undo", args, (JSON, ""))
        .await
}

async fn send(fixture: &Fixture, token: &str, name: &str, args: Value) -> Value {
    if matches!(name, "diagnostics_summary" | "import_receipt_get") {
        fixture.call(token, name, args, JSON, "").await
    } else {
        fixture.admitted_call(token, name, args, (JSON, "")).await.0
    }
}

async fn set_rule_changes(fixture: &Fixture, value: &str) {
    sqlx::query("UPDATE checklist.projects SET agent_rule_changes=$2 WHERE id=$1")
        .bind(PROJECT)
        .bind(value)
        .execute(&fixture.pool)
        .await
        .unwrap();
}
