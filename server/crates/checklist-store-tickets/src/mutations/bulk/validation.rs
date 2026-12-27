use super::*;
use crate::mutations::validate_tags;
use checklist_domain::tickets::action_category;

pub(super) async fn validate(
    db: &mut PgConnection,
    p: &str,
    kind: &str,
    change: &Value,
) -> Result<(), Fault> {
    validate_keys(kind, change)?;
    match kind {
        "status" => status(change),
        "readiness" => readiness::validate(change),
        "archive" => action(change, &["archive", "unarchive", "trash", "restore"]),
        "tags" => tags(db, p, change).await,
        "assignee" => change
            .get("planned_assignee")
            .map(|_| ())
            .ok_or_else(|| Fault::code("INVALID_INPUT")),
        "epic" => id(&change["epic_id"])
            .map(|_| ())
            .map_err(|_| Fault::code("EPIC_REQUIRED")),
        "triage" => triage::validate(change),
        _ => Err(Fault::code("INVALID_INPUT")),
    }
}

fn validate_keys(kind: &str, change: &Value) -> Result<(), Fault> {
    let keys: &[&str] = match kind {
        "status" => &["action", "reason"],
        "readiness" => &["to"],
        "archive" => &["action"],
        "tags" => &["add", "remove"],
        "assignee" => &["planned_assignee", "assignment_reason"],
        "epic" => &["epic_id"],
        "triage" => &["triage_id", "action"],
        _ => return Err(Fault::code("INVALID_INPUT")),
    };
    let fields = change
        .as_object()
        .ok_or_else(|| Fault::code("INVALID_INPUT"))?;
    if fields
        .keys()
        .any(|key| key != "kind" && !keys.contains(&key.as_str()))
    {
        return Err(Fault::code("INVALID_INPUT"));
    }
    Ok(())
}

fn status(change: &Value) -> Result<(), Fault> {
    let action = string(&change["action"], 40, false)?;
    if action_category(action).is_none() {
        return Err(Fault::code("INVALID_INPUT"));
    }
    let mandatory = matches!(action, "reopen" | "cancel");
    if mandatory || change.get("reason").is_some() {
        string(&change["reason"], 4000, !mandatory)?;
    }
    Ok(())
}

fn action(change: &Value, allowed: &[&str]) -> Result<(), Fault> {
    change["action"]
        .as_str()
        .filter(|action| allowed.contains(action))
        .map(|_| ())
        .ok_or_else(|| Fault::code("INVALID_INPUT"))
}

async fn tags(db: &mut PgConnection, p: &str, change: &Value) -> Result<(), Fault> {
    let add = validate_tags(db, p, change.get("add")).await?;
    let remove = validate_tags(db, p, change.get("remove")).await?;
    if (add.is_empty() && remove.is_empty()) || add.iter().any(|id| remove.contains(id)) {
        return Err(Fault::code("INVALID_INPUT"));
    }
    Ok(())
}
