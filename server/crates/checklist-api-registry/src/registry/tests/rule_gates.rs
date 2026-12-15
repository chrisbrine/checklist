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
    set_rule_changes(&fixture, "owner_only").await;
    for (name, args) in samples() {
        let reply = send(&fixture, &token, name, args).await;
        let expected = rule_change_refusal(name).unwrap();
        assert_eq!(reply["error"]["code"], expected, "{name}: {reply}");
    }
    set_rule_changes(&fixture, "allowed").await;
    for (name, args) in samples() {
        let reply = send(&fixture, &token, name, args).await;
        let refused = rule_change_refusal(name).unwrap();
        assert_ne!(
            reply["error"]["code"], refused,
            "{name} still refused: {reply}"
        );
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
