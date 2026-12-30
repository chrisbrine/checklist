//! Narrow native communication records to the shared browser receipt schema.
//! Also repair cached successes written by desktop builds before this projection.
use super::Intent;
use anyhow::{Context, Result, ensure};
use checklist_desktop_core::TransportReply;
use checklist_wire::browser_write::{BrowserAction, CommandReceipt, ProofKind};
use serde_json::{Value, json};
use uuid::Uuid;

pub(crate) fn cached(reply: &TransportReply, intent: &Intent, id: Uuid) -> Result<TransportReply> {
    let mut reply = reply.clone();
    if BrowserAction::from_method(intent.method()?).is_none() || reply.status != 200 {
        return Ok(reply);
    }
    let mut page: Value = serde_json::from_str(reply.body.as_deref().context("missing receipt")?)?;
    ensure!(
        page["command_id"] == id.to_string()
            && page["proof_kind"] == "owner_device"
            && page["status"] == "succeeded",
        "wrong cached receipt"
    );
    let result = page["result"].take();
    page["result"] = project(intent, result, id)?;
    reply.body = Some(page.to_string());
    Ok(reply)
}

pub(crate) fn project(intent: &Intent, mut record: Value, id: Uuid) -> Result<Value> {
    let method = intent.method()?;
    let Some(action) = BrowserAction::from_method(method) else {
        return Ok(record);
    };
    let project = intent.project.as_deref().context("missing project")?;
    ensure!(record["project_id"] == project, "wrong project");
    let value = if record.get("id").is_none() {
        record
    } else if action == BrowserAction::MessageSend {
        message(&record)?
    } else {
        if let Some(revision) = record["revision"].as_i64() {
            record["revision"] = json!(revision.to_string());
        }
        json!({"project_id":project,"request_id":record["id"],"revision":record["revision"],
            "state":record["state"],"owner_snoozed":record["owner_snoozed"]})
    };
    if action != BrowserAction::MessageSend {
        ensure!(
            value["request_id"] == intent.args["request_id"],
            "wrong request"
        );
    }
    let receipt: CommandReceipt = serde_json::from_value(json!({
        "command_id":id,"status":"succeeded","proof_kind":"owner_device","result":value
    }))?;
    ensure!(
        receipt.matches_method_with_proof(Some(project), method, ProofKind::OwnerDevice),
        "invalid communication receipt"
    );
    Ok(value)
}

fn message(record: &Value) -> Result<Value> {
    let deliveries = record["deliveries"]
        .as_array()
        .context("missing deliveries")?;
    let rows: Vec<_> = deliveries.iter().map(|delivery| json!({
        "id":delivery["id"],"recipient_session_id":delivery["recipient_session_id"],"state":delivery["state"]
    })).collect();
    Ok(
        json!({"project_id":record["project_id"],"message_id":record["id"],
        "delivery_status":record["delivery_status"],"deliveries":rows}),
    )
}
