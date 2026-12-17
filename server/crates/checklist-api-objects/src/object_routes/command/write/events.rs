use super::{Intent, finish_write};
use checklist_object_operations::versions::Error as ObjectsError;
use checklist_store_admission::{CommandOutcome, TransactionWork};
use checklist_store_core::Error;
use checklist_store_runtime::events::EventDraft;
use serde_json::{Value, json};
use uuid::Uuid;

pub(super) fn finish_attachment_update(
    intent: &Intent,
    result: Result<Value, ObjectsError>,
    (project, principal, proof): (&str, String, Option<Uuid>),
) -> Result<TransactionWork<CommandOutcome>, Error> {
    let event = result.as_ref().ok().map(|data| EventDraft {
        id: Uuid::new_v4(),
        project_id: Some(project.into()),
        entity_id: data["id"].as_str().map(str::to_owned),
        actor: principal,
        kind: "attachment_updated".into(),
        entity_kind: Some("attachment".into()),
        entity_revision: data["revision"].as_i64(),
        visibility: "project".into(),
        visibility_key: None,
        owner_proof_id: proof,
        payload: json!({
            "attachment_id": data["id"],
            "task_id": data["task_id"],
            "revision": data["revision"],
            "unlinked": data["unlinked"],
        }),
    });
    let mut work = finish_write(intent, result)?;
    work.events.extend(event);
    Ok(work)
}

fn settlement_entity_kind(data: &Value, original: bool, global: bool) -> Option<String> {
    if global {
        return None;
    }
    let attachment = original
        || data["family"]
            .as_str()
            .is_some_and(|f| f.starts_with("attachment_") || f == "finalized_attachment_import");
    Some(if attachment { "attachment" } else { "object" }.into())
}

pub(super) fn finish_settlement(
    intent: &Intent,
    result: Result<(Value, bool), ObjectsError>,
    (project, principal, proof): (&str, String, Option<Uuid>),
    original: bool,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    let event = result
        .as_ref()
        .ok()
        .filter(|(_, changed)| *changed)
        .map(|(data, _)| {
            let kind = if original {
                "attachment_original_loss_settled"
            } else {
                "storage_managed_file_loss_settled"
            };
            let entity = data["task_id"]
                .as_str()
                .or_else(|| data["attachment_id"].as_str())
                .or_else(|| data["record_id"].as_str());
            let global = data["family"] == "historical_backup_catalog";
            EventDraft {
                id: Uuid::new_v4(),
                project_id: (!global).then(|| project.into()),
                entity_id: entity.map(str::to_owned),
                actor: principal,
                kind: kind.into(),
                entity_kind: settlement_entity_kind(data, original, global),
                entity_revision: None,
                visibility: if global { "owner" } else { "project" }.into(),
                visibility_key: None,
                owner_proof_id: proof,
                payload: data.clone(),
            }
        });
    let mut work = finish_write(intent, result.map(|(value, _)| value))?;
    work.events.extend(event);
    Ok(work)
}
