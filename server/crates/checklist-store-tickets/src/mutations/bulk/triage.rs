use super::*;
use checklist_store_events::EventDraft;
use checklist_store_projects::keys::{KeyKind, raw_str, resolve_id};
use std::collections::BTreeMap;

pub(super) fn validate(change: &Value) -> Result<(), Fault> {
    id(&change["triage_id"])
        .and_then(|_| string(&change["triage_id"], 512, false))
        .map_err(|_| Fault::Rule("INVALID_INPUT", json!({"field":"triage_id"})))?;
    if !matches!(change["action"].as_str(), Some("add" | "remove")) {
        return Err(Fault::Rule("INVALID_INPUT", json!({"field":"action"})));
    }
    Ok(())
}

/// Refuse a Triage apply whose rows do not carry the preview's membership snapshot.
pub(super) fn require_snapshots(tasks: &[Value]) -> Result<(), Fault> {
    if tasks
        .iter()
        .any(|task| task.get("expected_membership").is_none())
    {
        return Err(Fault::Rule(
            "REVISION_REQUIRED",
            json!({
                "field": "tasks[].expected_membership",
                "next_step": "Preview first and pass each row's current_membership as expected_membership."
            }),
        ));
    }
    Ok(())
}

/// Report the row's current membership snapshot and compare it with the caller's preview.
pub(super) async fn check_snapshot(
    db: &mut PgConnection,
    (p, task): (&str, &str),
    input: &Value,
    row: &mut Value,
) -> Result<(), Fault> {
    let snapshot = memberships(db, p, task).await?;
    let current = Digest::canonical(&snapshot)
        .map_err(Error::from)?
        .to_string();
    row["current_membership"] = json!(&current);
    match input["expected_membership"].as_str() {
        Some(expected) if expected != current => Err(Fault::code("MEMBERSHIP_CONFLICT")),
        _ => Ok(()),
    }
}

/// Explain a Triage-specific row refusal; other codes use the shared reasons.
pub(super) fn failure_reason(code: &str, undo: bool) -> Option<&'static str> {
    Some(match (code, undo) {
        ("MEMBERSHIP_CONFLICT", false) => {
            "This ticket's Triage membership changed after the preview. Preview again."
        }
        ("UNDO_TRIAGE_ARCHIVED", true) => {
            "Undo cannot restore membership because the receipt does not authorize adding to the archived prior Triage."
        }
        ("TRIAGE_ORCHESTRATED", _) => {
            "Only the Triage orchestrator or the owner can add or remove members here."
        }
        ("TRIAGE_ORCHESTRATION_RECOVERY_REQUIRED", _) => {
            "You orchestrate this Triage from a changed authorization generation; resume it first."
        }
        ("TRIAGE_MEMBERSHIP_CONFLICT", _) => {
            "Only an orchestrator of one of the two Triages or the owner can move this ticket."
        }
        ("INVALID_TRANSITION", _) => {
            "An archived Triage or a closed or trashed ticket cannot accept this membership."
        }
        _ => return None,
    })
}

pub(super) async fn apply(
    db: &mut PgConnection,
    p: &str,
    task: &Value,
    mutation: &Mutation<'_>,
    effects: &mut Effects<'_>,
) -> Result<i64, Fault> {
    let task_id = id(&task["id"])?;
    if let Some(original) = mutation.original {
        if let Some(change) = undo(db, p, task_id, task, original).await? {
            change_membership(db, p, task, change, effects).await?;
        }
    } else {
        let change = mutation.change;
        let triage = resolve_id(
            db,
            p,
            KeyKind::Triage,
            "triage_id",
            raw_str("triage_id", &change["triage_id"])?,
        )
        .await?;
        let action = change["action"].as_str().ok_or(Error::InvalidInput)?;
        let change = TriageMembershipChange {
            triage: &triage,
            action,
            restore: None,
        };
        change_membership(db, p, task, change, effects).await?;
    }
    Ok(bump_revision(db, p, task_id).await?)
}

async fn change_membership(
    db: &mut PgConnection,
    p: &str,
    task: &Value,
    change: TriageMembershipChange<'_>,
    effects: &mut Effects<'_>,
) -> Result<(), Fault> {
    (effects.triage_membership)(db, p, task, change, effects.actor, effects.events).await
}

async fn undo<'a>(
    db: &mut PgConnection,
    p: &str,
    task_id: &str,
    task: &Value,
    original: &'a Value,
) -> Result<Option<TriageMembershipChange<'a>>, Fault> {
    let row = undo_row(db, p, task_id, task, original).await?;
    if row["after_triages"] != json!(memberships(db, p, task_id).await?) {
        return Err(Fault::code("UNDO_CONFLICT"));
    }
    let before = row["before_triages"][0]["triage_id"].as_str();
    let after = row["after_triages"][0]["triage_id"].as_str();
    if before == after {
        return Ok(None);
    }
    if let Some(triage) = before {
        let restore = match original["auto_archived_triages"][triage].as_i64() {
            Some(revision) => TriageRestore::AutoArchived(revision),
            None if row["before_triage_archived"] == true => TriageRestore::AlreadyArchived,
            None => TriageRestore::Open,
        };
        return Ok(Some(TriageMembershipChange {
            triage,
            action: "add",
            restore: Some(restore),
        }));
    }
    Ok(after.map(|triage| TriageMembershipChange {
        triage,
        action: "remove",
        restore: None,
    }))
}

pub(super) async fn before_memberships(
    db: &mut PgConnection,
    (project, task): (&str, &str),
    row: &mut Value,
    mutation: &Mutation<'_>,
) -> Result<Vec<Value>, Fault> {
    let before = memberships(db, project, task).await?;
    if mutation.original.is_none()
        && mutation.change["kind"] == "triage"
        && let Some(triage) = before.first().and_then(|m| m["triage_id"].as_str())
    {
        let archived: bool = sqlx::query_scalar(
            "SELECT archived FROM checklist.triages WHERE project_id=$1 AND id=$2",
        )
        .bind(project)
        .bind(triage)
        .fetch_one(db)
        .await?;
        row["before_triage_archived"] = json!(archived);
    }
    Ok(before)
}

pub(super) fn record_auto_archives(receipt: &mut Value, events: &[EventDraft]) {
    if receipt["kind"] == "task_bulk_edit" && receipt["changes"]["kind"] == "triage" {
        let archived = auto_archived(events);
        if !archived.is_empty() {
            receipt["auto_archived_triages"] = json!(archived);
        }
    }
}

fn auto_archived(events: &[EventDraft]) -> BTreeMap<&str, i64> {
    let mut archived = BTreeMap::new();
    for event in events
        .iter()
        .filter(|event| event.entity_kind.as_deref() == Some("group"))
    {
        if let (Some(id), Some(rev)) = (event.entity_id.as_deref(), event.entity_revision)
            && (event.kind == "triage_archived_automatically" || archived.contains_key(id))
        {
            archived.insert(id, rev);
        }
    }
    archived
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_triage_change_fields() {
        for action in ["add", "remove"] {
            assert!(validate(&json!({"triage_id":"TF-T1","action":action})).is_ok());
        }
        for (change, field) in [
            (json!({"action":"add"}), "triage_id"),
            (json!({"triage_id":" ","action":"remove"}), "triage_id"),
            (json!({"triage_id":"TF-T1","action":"update"}), "action"),
        ] {
            assert!(matches!(
                validate(&change),
                Err(Fault::Rule("INVALID_INPUT", details)) if details["field"] == field
            ));
        }
    }
}
