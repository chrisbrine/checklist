use super::*;
use checklist_store_events::{EventDraft, auto_archived_triages};
use checklist_store_projects::keys::{KeyKind, raw_str, resolve_id};

pub(super) fn validate(change: &Value) -> Result<(), Fault> {
    let ok_id = id(&change["triage_id"]).and_then(|_| string(&change["triage_id"], 512, false));
    ok_id.map_err(|_| Fault::Rule("INVALID_INPUT", json!({"field":"triage_id"})))?;
    if !matches!(change["action"].as_str(), Some("add" | "remove")) {
        return Err(Fault::Rule("INVALID_INPUT", json!({"field":"action"})));
    }
    Ok(())
}

/// Refuse a Triage apply whose rows do not carry the preview's membership snapshot.
pub(super) fn require_snapshots(tasks: &[Value]) -> Result<(), Fault> {
    if tasks.iter().any(|t| t.get("expected_membership").is_none()) {
        let d = json!({
            "field": "tasks[].expected_membership",
            "next_step": "Preview first and pass each row's current_membership as expected_membership."
        });
        return Err(Fault::Rule("REVISION_REQUIRED", d));
    }
    Ok(())
}

/// Report the row's current membership snapshot and compare it with the caller's preview.
pub(super) fn check_snapshot(
    task: &str,
    m: &Mutation<'_>,
    inp: &Value,
    row: &mut Value,
) -> Result<(), Fault> {
    let empty = Vec::new();
    let snap = m.cache.memberships.get(task).unwrap_or(&empty);
    let cur = Digest::canonical(snap).map_err(Error::from)?.to_string();
    row["current_membership"] = json!(&cur);
    match inp["expected_membership"].as_str() {
        Some(exp) if exp != cur => Err(Fault::code("MEMBERSHIP_CONFLICT")),
        _ => Ok(()),
    }
}

/// Explain a Triage-specific row refusal; other codes use the shared reasons.
pub(super) fn failure_reason(code: &str, undo: bool) -> Option<&'static str> {
    checklist_domain::tickets::bulk_triage_failure_reason(code, undo)
}

pub(super) async fn apply(
    db: &mut PgConnection,
    p: &str,
    task: &Value,
    m: &Mutation<'_>,
    effects: &mut Effects<'_>,
) -> Result<i64, Fault> {
    let tid = id(&task["id"])?;
    if m.original.is_some() {
        if let Some(c) = undo(db, p, tid, task, m).await? {
            (effects.triage_membership)(db, p, task, c, effects.actor, effects.events).await?;
        }
    } else {
        let triage = match m.cache.target_triage.as_deref() {
            Some(c) => c.to_owned(),
            None => {
                let raw = raw_str("triage_id", &m.change["triage_id"])?;
                resolve_id(db, p, KeyKind::Triage, "triage_id", raw).await?
            }
        };
        let action = m.change["action"].as_str().ok_or(Error::InvalidInput)?;
        let c = TriageMembershipChange {
            triage: &triage,
            action,
            restore: None,
        };
        (effects.triage_membership)(db, p, task, c, effects.actor, effects.events).await?;
    }
    Ok(bump_revision(db, p, tid).await?)
}

async fn undo<'a>(
    db: &mut PgConnection,
    p: &str,
    tid: &str,
    task: &Value,
    m: &Mutation<'a>,
) -> Result<Option<TriageMembershipChange<'a>>, Fault> {
    let orig = m.original.ok_or_else(|| Fault::code("UNDO_UNAVAILABLE"))?;
    let row = undo_row(db, p, tid, task, m).await?;
    let empty = Vec::new();
    if row["after_triages"] != json!(m.cache.memberships.get(tid).unwrap_or(&empty)) {
        return Err(Fault::code("UNDO_CONFLICT"));
    }
    let before = row["before_triages"][0]["triage_id"].as_str();
    let after = row["after_triages"][0]["triage_id"].as_str();
    if before == after {
        return Ok(None);
    }
    if let Some(triage) = before {
        let restore = match orig["auto_archived_triages"][triage].as_i64() {
            Some(rev) => TriageRestore::AutoArchived(rev),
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

pub(super) async fn archived_flags(
    db: &mut PgConnection,
    p: &str,
    bmems: &HashMap<String, Vec<Value>>,
    m: &Mutation<'_>,
) -> Result<HashMap<String, bool>, Error> {
    if m.original.is_some() || m.change["kind"] != "triage" {
        return Ok(HashMap::new());
    }
    let mut set = HashSet::new();
    for v in bmems.values() {
        if let Some(tid) = v.first().and_then(|x| x["triage_id"].as_str()) {
            set.insert(tid);
        }
    }
    let tids: Vec<&str> = set.into_iter().collect();
    if tids.is_empty() {
        return Ok(HashMap::new());
    }
    let sql = "SELECT id::text, archived FROM checklist.triages WHERE project_id=$1 AND id=ANY($2::text[])";
    Ok(sqlx::query_as::<_, (String, bool)>(sql)
        .bind(p)
        .bind(&tids)
        .fetch_all(db)
        .await?
        .into_iter()
        .collect())
}

pub(super) fn record_before_archived(
    before: &[Value],
    map: &HashMap<String, bool>,
    row: &mut Value,
    m: &Mutation<'_>,
) {
    if m.original.is_none()
        && m.change["kind"] == "triage"
        && let Some(tid) = before.first().and_then(|v| v["triage_id"].as_str())
        && let Some(&archived) = map.get(tid)
    {
        row["before_triage_archived"] = json!(archived);
    }
}

pub(super) fn record_auto_archives(receipt: &mut Value, events: &[EventDraft]) {
    if receipt["kind"] == "task_bulk_edit" && receipt["changes"]["kind"] == "triage" {
        let archived = auto_archived_triages(events);
        if !archived.is_empty() {
            receipt["auto_archived_triages"] = json!(archived);
        }
    }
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
            assert!(
                matches!(validate(&change), Err(Fault::Rule("INVALID_INPUT", d)) if d["field"] == field)
            );
        }
    }
}
