use super::{KeyKind, resolve_id};
use crate::Fault;
use serde_json::{Map, Value, json};
use sqlx::PgConnection;

/// Return a copy of `args` with all project-scoped task/epic/triage keys resolved to canonical IDs.
/// Leaves the caller's original `args` untouched so command-admission digests remain exact.
pub async fn resolve_args(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
) -> Result<Value, Fault> {
    resolve_args_for_method(db, project, "", args).await
}

/// Method-aware variant of [`resolve_args`] that preserves per-row handling for bulk operations,
/// historical unresolved targets in `relation_import`, and exact group kinds.
pub async fn resolve_args_for_method(
    db: &mut PgConnection,
    project: &str,
    method: &str,
    args: &Value,
) -> Result<Value, Fault> {
    let mut out = args.clone();
    let Some(map) = out.as_object_mut() else {
        return Ok(out);
    };
    resolve_top_fields(db, project, map).await?;
    resolve_group_id(db, project, method, map).await?;
    resolve_nested_objects(db, project, map).await?;
    resolve_task_arrays(db, project, method, map).await?;
    resolve_special_arrays(db, project, method, map).await?;
    resolve_revision_maps(db, project, map).await?;
    Ok(out)
}

async fn resolve_top_fields(
    db: &mut PgConnection,
    project: &str,
    map: &mut Map<String, Value>,
) -> Result<(), Fault> {
    for (field, kind) in [
        ("task_id", KeyKind::Task),
        ("target_task_id", KeyKind::Task),
        ("epic_id", KeyKind::Epic),
        ("from_epic_id", KeyKind::Epic),
        ("triage_id", KeyKind::Triage),
    ] {
        resolve_string_field(db, project, map, field, kind).await?;
    }
    Ok(())
}

async fn resolve_group_id(
    db: &mut PgConnection,
    project: &str,
    method: &str,
    map: &mut Map<String, Value>,
) -> Result<(), Fault> {
    let Some(raw) = map.get("group_id").and_then(Value::as_str).map(str::to_owned) else {
        return Ok(());
    };
    let kind = map.get("kind").and_then(Value::as_str).or_else(|| {
        if method.starts_with("epic_") {
            Some("epic")
        } else if method.starts_with("triage_") {
            Some("triage")
        } else {
            None
        }
    });
    let resolved = match kind {
        Some("epic") => resolve_id(db, project, KeyKind::Epic, "group_id", &raw).await?,
        Some("triage") => resolve_id(db, project, KeyKind::Triage, "group_id", &raw).await?,
        _ => resolve_untyped_group(db, project, &raw).await?,
    };
    map.insert("group_id".into(), Value::String(resolved));
    Ok(())
}

async fn resolve_untyped_group(
    db: &mut PgConnection,
    project: &str,
    raw: &str,
) -> Result<String, Fault> {
    let triage = resolve_id(db, project, KeyKind::Triage, "group_id", raw).await;
    let epic = resolve_id(db, project, KeyKind::Epic, "group_id", raw).await;
    match (triage, epic) {
        (Ok(_), Ok(_)) => Err(Fault::Rule("CONFLICT", json!({"field": "group_id"}))),
        (Ok(id), Err(Fault::Rule("NOT_FOUND", _))) | (Err(Fault::Rule("NOT_FOUND", _)), Ok(id)) => {
            Ok(id)
        }
        (Err(err), _) => Err(err),
        (_, Err(err)) => Err(err),
    }
}

async fn resolve_nested_objects(
    db: &mut PgConnection,
    project: &str,
    map: &mut Map<String, Value>,
) -> Result<(), Fault> {
    for container in ["patch", "changes"] {
        if let Some(obj) = map.get_mut(container).and_then(Value::as_object_mut) {
            resolve_string_field(db, project, obj, "epic_id", KeyKind::Epic).await?;
        }
    }
    if let Some(target) = map.get_mut("target").and_then(Value::as_object_mut) {
        resolve_string_field(db, project, target, "task_id", KeyKind::Task).await?;
    }
    if let Some(entity) = map.get_mut("entity").and_then(Value::as_object_mut)
        && let Some(kind) = entity_kind(entity.get("kind").and_then(Value::as_str))
    {
        resolve_string_field(db, project, entity, "id", kind).await?;
    }
    Ok(())
}

async fn resolve_task_arrays(
    db: &mut PgConnection,
    project: &str,
    method: &str,
    map: &mut Map<String, Value>,
) -> Result<(), Fault> {
    let skip_tasks = matches!(method, "task_bulk_edit" | "task_bulk_undo");
    for field in ["tasks", "members", "task_ids", "changes"] {
        if skip_tasks && field == "tasks" {
            continue;
        }
        let Some(items) = map.get_mut(field).and_then(Value::as_array_mut) else {
            continue;
        };
        for item in items.iter_mut() {
            resolve_task_entry(db, project, field, item).await?;
        }
    }
    Ok(())
}

async fn resolve_task_entry(
    db: &mut PgConnection,
    project: &str,
    field: &str,
    item: &mut Value,
) -> Result<(), Fault> {
    if let Some(raw) = item.as_str() {
        let resolved = resolve_id(db, project, KeyKind::Task, field, raw).await?;
        *item = Value::String(resolved);
    } else if let Some(obj) = item.as_object_mut() {
        resolve_string_field(db, project, obj, "task_id", KeyKind::Task).await?;
        resolve_checks_causes(db, project, obj).await?;
    }
    Ok(())
}

async fn resolve_special_arrays(
    db: &mut PgConnection, project: &str, method: &str, map: &mut Map<String, Value>,
) -> Result<(), Fault> {
    resolve_checks_causes(db, project, map).await?;
    resolve_selections(db, project, map).await?;
    resolve_roles(db, project, map).await?;
    if method == "relation_import" {
        resolve_import_relations(db, project, map).await?;
        resolve_import_aliases(db, project, map).await?;
    }
    Ok(())
}

async fn resolve_selections(db: &mut PgConnection, project: &str, map: &mut Map<String, Value>) -> Result<(), Fault> {
    let Some(selections) = map.get_mut("selections").and_then(Value::as_array_mut) else { return Ok(()); };
    for item in selections {
        let Some(target) = item.get_mut("target").and_then(Value::as_object_mut) else { continue; };
        resolve_string_field(db, project, target, "task_id", KeyKind::Task).await?;
    }
    Ok(())
}

async fn resolve_roles(db: &mut PgConnection, project: &str, map: &mut Map<String, Value>) -> Result<(), Fault> {
    let Some(roles) = map.get_mut("roles").and_then(Value::as_array_mut) else { return Ok(()); };
    for item in roles {
        let Some(obj) = item.as_object_mut() else { continue; };
        resolve_string_field(db, project, obj, "ticket_id", KeyKind::Task).await?;
        resolve_string_field(db, project, obj, "triage_id", KeyKind::Triage).await?;
    }
    Ok(())
}

async fn resolve_checks_causes(db: &mut PgConnection, project: &str, map: &mut Map<String, Value>) -> Result<(), Fault> {
    let Some(checks) = map.get_mut("checks").and_then(Value::as_array_mut) else { return Ok(()); };
    for check in checks {
        let Some(obj) = check.as_object_mut() else { continue; };
        resolve_string_field(db, project, obj, "cause_task_id", KeyKind::Task).await?;
    }
    Ok(())
}

async fn resolve_import_relations(db: &mut PgConnection, project: &str, map: &mut Map<String, Value>) -> Result<(), Fault> {
    let Some(relations) = map.get_mut("relations").and_then(Value::as_array_mut) else { return Ok(()); };
    for item in relations {
        let Some(obj) = item.as_object_mut() else { continue; };
        resolve_string_field(db, project, obj, "source_task_id", KeyKind::Task).await?;
        resolve_soft_task_field(db, project, obj, "target_task_id").await?;
    }
    Ok(())
}

async fn resolve_import_aliases(db: &mut PgConnection, project: &str, map: &mut Map<String, Value>) -> Result<(), Fault> {
    let Some(aliases) = map.get_mut("aliases").and_then(Value::as_array_mut) else { return Ok(()); };
    for item in aliases {
        let Some(obj) = item.as_object_mut() else { continue; };
        resolve_string_field(db, project, obj, "task_id", KeyKind::Task).await?;
        resolve_string_field(db, project, obj, "target_task_id", KeyKind::Task).await?;
    }
    Ok(())
}

async fn resolve_soft_task_field(
    db: &mut PgConnection,
    project: &str,
    map: &mut Map<String, Value>,
    field: &str,
) -> Result<(), Fault> {
    let Some(raw) = map.get(field).and_then(Value::as_str) else {
        return Ok(());
    };
    match resolve_id(db, project, KeyKind::Task, field, raw).await {
        Ok(resolved) => {
            map.insert(field.to_owned(), Value::String(resolved));
            Ok(())
        }
        Err(Fault::Rule("NOT_FOUND", _)) => Ok(()),
        Err(err) => Err(err),
    }
}

async fn resolve_revision_maps(
    db: &mut PgConnection,
    project: &str,
    map: &mut Map<String, Value>,
) -> Result<(), Fault> {
    for field in [
        "expected_task_revisions",
        "expected_member_revisions",
        "expected_direction_cursors",
    ] {
        resolve_single_revision_map(db, project, map, field).await?;
    }
    Ok(())
}

async fn resolve_single_revision_map(
    db: &mut PgConnection,
    project: &str,
    map: &mut Map<String, Value>,
    field: &str,
) -> Result<(), Fault> {
    let Some(entries) = map.get_mut(field).and_then(Value::as_object_mut) else {
        return Ok(());
    };
    let mut rebuilt = Map::with_capacity(entries.len());
    for (raw_key, revision) in std::mem::take(entries) {
        let resolved = resolve_id(db, project, KeyKind::Task, field, &raw_key).await?;
        if rebuilt.insert(resolved, revision).is_some() {
            return Err(Fault::Rule("INVALID_INPUT", json!({"field": field})));
        }
    }
    *entries = rebuilt;
    Ok(())
}

async fn resolve_string_field(
    db: &mut PgConnection,
    project: &str,
    map: &mut Map<String, Value>,
    field: &str,
    kind: KeyKind,
) -> Result<(), Fault> {
    let Some(raw) = map.get(field).and_then(Value::as_str) else {
        return Ok(());
    };
    let resolved = resolve_id(db, project, kind, field, raw).await?;
    map.insert(field.to_owned(), Value::String(resolved));
    Ok(())
}

pub(super) fn entity_kind(kind: Option<&str>) -> Option<KeyKind> {
    match kind {
        Some("task" | "ticket") => Some(KeyKind::Task),
        Some("epic") => Some(KeyKind::Epic),
        Some("triage") => Some(KeyKind::Triage),
        _ => None,
    }
}
