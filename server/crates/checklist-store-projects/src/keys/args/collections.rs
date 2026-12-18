//! Array and revision-map key resolution helpers for command arguments.

use super::super::{KeyKind, resolve_id};
use super::resolve_string_field;
use crate::Fault;
use serde_json::{Map, Value, json};
use sqlx::PgConnection;

pub(super) async fn resolve_special_arrays(
    db: &mut PgConnection,
    project: &str,
    method: &str,
    map: &mut Map<String, Value>,
) -> Result<(), Fault> {
    resolve_task_item_field(db, project, map, "checks", "cause_task_id").await?;
    resolve_task_item_field(db, project, map, "links", "target_task_id").await?;
    resolve_task_item_field(db, project, map, "proposals", "task_id").await?;
    resolve_task_item_field(db, project, map, "proposed_scopes", "task_id").await?;
    resolve_selections(db, project, map).await?;
    resolve_roles(db, project, map).await?;
    if method == "relation_import" {
        resolve_import_relations(db, project, map).await?;
        resolve_import_aliases(db, project, map).await?;
    }
    Ok(())
}

pub(super) async fn resolve_task_item_field(
    db: &mut PgConnection,
    project: &str,
    map: &mut Map<String, Value>,
    array_key: &str,
    field: &str,
) -> Result<(), Fault> {
    let Some(items) = map.get_mut(array_key).and_then(Value::as_array_mut) else {
        return Ok(());
    };
    for item in items {
        let Some(obj) = item.as_object_mut() else {
            continue;
        };
        resolve_string_field(db, project, obj, field, KeyKind::Task).await?;
    }
    Ok(())
}

async fn resolve_selections(
    db: &mut PgConnection,
    project: &str,
    map: &mut Map<String, Value>,
) -> Result<(), Fault> {
    let Some(selections) = map.get_mut("selections").and_then(Value::as_array_mut) else {
        return Ok(());
    };
    for item in selections {
        let Some(target) = item.get_mut("target").and_then(Value::as_object_mut) else {
            continue;
        };
        resolve_string_field(db, project, target, "task_id", KeyKind::Task).await?;
    }
    Ok(())
}

async fn resolve_roles(
    db: &mut PgConnection,
    project: &str,
    map: &mut Map<String, Value>,
) -> Result<(), Fault> {
    let Some(roles) = map.get_mut("roles").and_then(Value::as_array_mut) else {
        return Ok(());
    };
    for item in roles {
        let Some(obj) = item.as_object_mut() else {
            continue;
        };
        resolve_string_field(db, project, obj, "ticket_id", KeyKind::Task).await?;
        resolve_string_field(db, project, obj, "triage_id", KeyKind::Triage).await?;
    }
    Ok(())
}

async fn resolve_import_relations(
    db: &mut PgConnection,
    project: &str,
    map: &mut Map<String, Value>,
) -> Result<(), Fault> {
    let Some(relations) = map.get_mut("relations").and_then(Value::as_array_mut) else {
        return Ok(());
    };
    for item in relations {
        let Some(obj) = item.as_object_mut() else {
            continue;
        };
        resolve_string_field(db, project, obj, "source_task_id", KeyKind::Task).await?;
        resolve_soft_task_field(db, project, obj, "target_task_id").await?;
    }
    Ok(())
}

async fn resolve_import_aliases(
    db: &mut PgConnection,
    project: &str,
    map: &mut Map<String, Value>,
) -> Result<(), Fault> {
    let Some(aliases) = map.get_mut("aliases").and_then(Value::as_array_mut) else {
        return Ok(());
    };
    for item in aliases {
        let Some(obj) = item.as_object_mut() else {
            continue;
        };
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

pub(super) async fn resolve_revision_maps(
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
