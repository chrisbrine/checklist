use super::*;
struct Fields<'a> {
    title: &'a str,
    brief: &'a str,
    kind: &'a str,
    priority: &'a str,
    readiness: &'a str,
    epic: &'a str,
}
struct Assignment<'a> {
    patched: bool,
    changed: bool,
    reason: Option<&'a str>,
    owner: bool,
    assignee: Option<&'a str>,
    provenance: Option<(&'a str, Value)>,
}
struct Change {
    value: Value,
    removed: serde_json::Map<String, Value>,
    replace_starter_fields: bool,
    acceptance_changes: i64,
    order: Option<i64>,
}
pub(super) async fn apply(
    db: &mut PgConnection,
    p: &str,
    before: &Value,
    args: &Value,
    actor: &Actor,
    events: &mut Vec<EventDraft>,
) -> Result<i64, Fault> {
    let id = before["id"].as_str().ok_or(Error::Conflict)?;
    let patch = validated_patch(args)?;
    let mut update = before.clone();
    for (key, value) in patch {
        update[key] = value.clone();
    }
    let fields = validated_fields(before, &update, patch)?;
    let tags = update_tags(db, p, id, fields.epic, patch).await?;
    let assigned = update_assignment(db, p, (before, &update), patch, fields.kind, actor).await?;
    let change = change_details(before, patch, &update, &assigned, tags, fields.kind)?;
    let rev: i64 = sqlx::query_scalar("UPDATE checklist.tickets SET title=$3,brief=$4,kind=$5,priority=$6,
        readiness=$7,sort_order=$8,
        assigned_owner=CASE WHEN $13 THEN $9 ELSE assigned_owner END,
        assigned_session_id=CASE WHEN $13 THEN $10 ELSE assigned_session_id END,
        details=(details - (CASE WHEN $14 THEN ARRAY['starter_fields'] ELSE ARRAY[]::text[] END
                      || CASE WHEN $15 THEN ARRAY['assignment_reason'] ELSE ARRAY[]::text[] END)) || $11,
        current_manifest_id=CASE WHEN $12 THEN NULL ELSE current_manifest_id END,
        revision=revision+1,updated_at=statement_timestamp() WHERE project_id=$1 AND id=$2 RETURNING revision::bigint")
        .bind(p).bind(id).bind(fields.title).bind(fields.brief).bind(fields.kind).bind(fields.priority).bind(fields.readiness).bind(change.order)
        .bind(assigned.owner).bind(assigned.assignee).bind(change.value).bind(change.acceptance_changes!=0).bind(assigned.patched).bind(change.replace_starter_fields).bind(assigned.changed).fetch_one(&mut *db).await?;
    let audit = edit_audit(before, &update, patch, &assigned, change.removed, actor);
    events.push(actor.event(p, (id, "task"), "task_edited", rev, audit));
    Ok(rev)
}
fn validated_fields<'a>(
    before: &Value,
    update: &'a Value,
    patch: &serde_json::Map<String, Value>,
) -> Result<Fields<'a>, Fault> {
    let title = string(&update["title"], 2000, false)?;
    let brief = update
        .get("brief")
        .map(|v| string(v, 65536, true))
        .transpose()?
        .unwrap_or_default();
    let kind = string(&update["kind"], 30, false)?;
    validate_kind(kind)?;
    if update["kind"] != before["kind"] && has_work(before) {
        return Err(Fault::code("CLAIM_CONFLICT"));
    }
    let priority = string(&update["priority"], 30, false)?;
    validate_priority(priority)?;
    let readiness = update["readiness"]
        .as_str()
        .filter(|s| matches!(*s, "draft" | "ready"))
        .ok_or_else(|| Fault::code("INVALID_INPUT"))?;
    if readiness == "ready" && brief.trim().is_empty() {
        return Err(Fault::code("NOT_READY"));
    }
    if patch.get("readiness").is_some_and(|v| v == "ready") && before["disposition"] == "superseded"
    {
        return Err(Fault::Rule(
            "TASK_SUPERSEDED",
            json!({"duplicate_of_task_id":before["duplicate_of_task_id"]}),
        ));
    }
    let epic = checklist_store_projects::id(&update["epic_id"])
        .map_err(|_| Fault::code("EPIC_REQUIRED"))?;
    if before["epic_id"] != epic {
        return Err(Fault::Rule(
            "EPIC_MOVE_REQUIRED",
            json!({"from_epic_id":before["epic_id"],"task_revision":before["revision"]}),
        ));
    }
    Ok(Fields {
        title,
        brief,
        kind,
        priority,
        readiness,
        epic,
    })
}
async fn update_tags(
    db: &mut PgConnection,
    p: &str,
    id: &str,
    epic: &str,
    patch: &serde_json::Map<String, Value>,
) -> Result<Option<Vec<String>>, Fault> {
    if patch.contains_key("epic_id") {
        epics::record_membership(db, p, epic).await?;
    }
    let tags = if patch.contains_key("tag_ids") {
        Some(validate_tags(db, p, patch.get("tag_ids")).await?)
    } else {
        None
    };
    if let Some(tags) = &tags {
        replace_tags(db, p, id, tags).await?;
    }
    Ok(tags)
}
async fn update_assignment<'a>(
    db: &mut PgConnection,
    p: &str,
    before_and_update: (&Value, &'a Value),
    patch: &'a serde_json::Map<String, Value>,
    kind: &str,
    actor: &Actor,
) -> Result<Assignment<'a>, Fault> {
    let (before, update) = before_and_update;
    let assignment_patch = patch.contains_key("planned_assignee");
    let old = &before["planned_assignee"];
    let new = &update["planned_assignee"];
    let changed_assignment = assignment_patch
        && (assignment_kind(old) != assignment_kind(new)
            || (assignment_kind(new) == "agent" && old != new));
    let supplied_reason = if assignment_patch {
        retirement_safe(db, p, before).await?;
        let reason = patch.get("assignment_reason");
        if changed_assignment && assignment_kind(old) != "unassigned" && reason.is_none() {
            return Err(Fault::code("INVALID_INPUT"));
        }
        reason.map(|value| string(value, 4000, false)).transpose()?
    } else {
        None
    };
    let (owner, assignee) = if assignment_patch || patch.contains_key("kind") {
        assignment(db, p, kind, update.get("planned_assignee")).await?
    } else {
        (false, None)
    };
    let provenance = assignment_provenance(
        db,
        p,
        patch.get("planned_assignee"),
        patch.get("assignment_reason"),
        actor,
    )
    .await?;
    Ok(Assignment {
        patched: assignment_patch,
        changed: changed_assignment,
        reason: supplied_reason,
        owner,
        assignee,
        provenance,
    })
}
fn change_details(
    before: &Value,
    patch: &serde_json::Map<String, Value>,
    update: &Value,
    assigned: &Assignment<'_>,
    tags: Option<Vec<String>>,
    kind: &str,
) -> Result<Change, Fault> {
    let acceptance_changes =
        i64::from(patch.contains_key("brief")) + i64::from(patch.contains_key("acceptance"));
    let order = update
        .get("order")
        .map(|v| v.as_i64().ok_or(Error::InvalidInput))
        .transpose()?;
    let mut details = json!({});
    for field in ["acceptance", "planned_assignee"] {
        if let Some(value) = patch.get(field) {
            details[field] = value.clone();
        }
    }
    if !assigned.patched
        && let Some(reason) = patch.get("assignment_reason")
    {
        details["assignment_reason"] = reason.clone();
    }
    let (removed, replace_starter_fields) =
        update_starter_fields(before, update, patch, kind, &mut details)?;
    if let Some(tags) = tags {
        details["tag_ids"] = json!(tags);
    }
    if let Some(reason) = assigned.reason {
        details["assignment_reason"] = json!(reason);
    }
    if let Some((reason, value)) = &assigned.provenance {
        details["assignment_reason"] = json!(reason);
        details["assignment_provenance"] = value.clone();
    }
    if acceptance_changes != 0 {
        details["acceptance_revision"] =
            json!(before["acceptance_revision"].as_i64().unwrap_or(1) + acceptance_changes);
    }
    Ok(Change {
        value: details,
        removed,
        replace_starter_fields,
        acceptance_changes,
        order,
    })
}
fn update_starter_fields(
    before: &Value,
    update: &Value,
    patch: &serde_json::Map<String, Value>,
    kind: &str,
    details: &mut Value,
) -> Result<(serde_json::Map<String, Value>, bool), Fault> {
    let mut removed = serde_json::Map::new();
    let mut replace_starter_fields = false;
    if let Some(supplied) = patch.get("starter_fields") {
        replace_starter_fields = true;
        if let Some(fields) = starter_fields(Some(supplied), kind)? {
            details["starter_fields"] = fields;
        }
    } else if update["kind"] != before["kind"] {
        replace_starter_fields = true;
        removed = retain_starter(before, kind, details);
    }
    Ok((removed, replace_starter_fields))
}
fn partition_starter(
    fields: &serde_json::Map<String, Value>,
    kind: &str,
) -> (
    serde_json::Map<String, Value>,
    serde_json::Map<String, Value>,
) {
    let mut removed = serde_json::Map::new();
    let mut kept = serde_json::Map::new();
    for (field, value) in fields {
        let target = if starter_limits(kind).iter().any(|(k, _)| *k == field) {
            &mut kept
        } else {
            &mut removed
        };
        target.insert(field.to_owned(), value.clone());
    }
    (kept, removed)
}
fn edit_audit(
    before: &Value,
    update: &Value,
    patch: &serde_json::Map<String, Value>,
    assigned: &Assignment<'_>,
    removed: serde_json::Map<String, Value>,
    actor: &Actor,
) -> Value {
    let mut audit = json!({});
    if patch.contains_key("planned_assignee") {
        audit = json!({"origin":actor.origin(),"from_assignee":before["planned_assignee"],
            "to_assignee":update["planned_assignee"]});
        if let Some(reason) = assigned.reason.or_else(|| {
            (!assigned.changed)
                .then(|| before["assignment_reason"].as_str())
                .flatten()
        }) {
            audit["assignment_reason"] = json!(reason);
        }
    }
    if !removed.is_empty() {
        audit["removed_starter_fields"] = Value::Object(removed);
    }
    audit
}

fn retain_starter(
    before: &Value,
    kind: &str,
    details: &mut Value,
) -> serde_json::Map<String, Value> {
    let Some(fields) = before["starter_fields"].as_object() else {
        return serde_json::Map::new();
    };
    let (kept, discarded) = partition_starter(fields, kind);

    if !kept.is_empty() {
        details["starter_fields"] = Value::Object(kept);
    }
    discarded
}
