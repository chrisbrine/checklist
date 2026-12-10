mod details;
use checklist_store_core::Error;
use checklist_store_projects::{CommandResult, Fault, id, string};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::{BTreeMap, BTreeSet};

const GROUP_FIELDS: &str = "g.details || jsonb_build_object('id',g.id,'project_id',g.project_id,
 'kind','triage','key',g.key,'revision',g.revision,'name',g.name,'archived',g.archived,
 'created_at',g.created_at,'updated_at',g.updated_at)";
const FIELDS: &[&str] = &[
    "id",
    "key",
    "revision",
    "project_id",
    "kind",
    "name",
    "purpose",
    "phase",
    "phase_requires_selection",
    "phase_source",
    "members",
    "task_ids",
    "archived",
    "created_at",
    "updated_at",
    "member_count",
    "status_state",
    "status_id",
    "status_name",
    "status_category",
    "derived_status",
    "active_attention",
    "active_navigation",
    "member_warnings",
    "orchestration",
    "orchestration_connection",
    "membership_history",
    "batches",
    "plan",
    "orchestrator",
    "member_counts_by_status",
    "default_exit",
    "archived_at",
    "archive_reason",
];

pub async fn group(db: &mut PgConnection, p: &str, triage: &str) -> Result<Value, Error> {
    let query =
        format!("SELECT {GROUP_FIELDS} FROM checklist.triages g WHERE project_id=$1 AND id=$2");
    sqlx::query_scalar(sqlx::AssertSqlSafe(query))
        .bind(p)
        .bind(triage)
        .fetch_optional(db)
        .await?
        .ok_or(Error::NotFound)
}

pub async fn project_view(db: &mut PgConnection, p: &str, triage: &str) -> CommandResult {
    let group = group(db, p, triage).await?;
    project_group(db, p, group, &BTreeSet::new()).await
}

#[derive(sqlx::FromRow)]
struct Member {
    task: String,
    data: Value,
    status: Option<String>,
    category: Option<String>,
    name: Option<String>,
    active: bool,
}

async fn project_group(
    db: &mut PgConnection,
    p: &str,
    mut result: Value,
    fields: &BTreeSet<&str>,
) -> CommandResult {
    let triage = result["id"].as_str().ok_or(Error::Conflict)?.to_owned();
    let wants = |name: &str| fields.is_empty() || fields.contains(name);
    let wants_any = |names: &[&str]| names.iter().any(|name| wants(name));
    if wants("phase") && result.get("phase").is_none() {
        result["phase"] = Value::Null;
    }
    result["phase_requires_selection"] = json!(false);
    result["phase_source"] = json!(if result["phase"].is_null() {
        "none"
    } else {
        "history_label"
    });
    if wants_any(&[
        "orchestration",
        "orchestration_connection",
        "active_attention",
        "orchestrator",
        "plan",
    ]) {
        details::orchestration(db, p, &triage, &mut result).await?;
    }
    if wants_any(&[
        "members",
        "task_ids",
        "member_count",
        "status_state",
        "status_id",
        "status_name",
        "status_category",
        "derived_status",
        "active_attention",
        "active_navigation",
        "member_counts_by_status",
    ]) {
        details::members(db, p, &triage, &mut result).await?;
    }
    details::history(db, p, &triage, &mut result, &wants).await?;
    if wants("member_warnings") {
        result["member_warnings"] = json!([]);
    }
    if !fields.is_empty() {
        result
            .as_object_mut()
            .ok_or(Error::Conflict)?
            .retain(|key, _| fields.contains(key.as_str()));
    }
    Ok(result)
}

fn requested_fields(args: &Value) -> Result<BTreeSet<&'static str>, Fault> {
    let mut fields = BTreeSet::new();
    let Some(value) = args.get("fields") else {
        return Ok(fields);
    };
    let requested = value
        .as_array()
        .filter(|f| f.len() <= 200)
        .ok_or_else(|| Fault::code("INVALID_INPUT"))?;
    for field in requested {
        let &name = field
            .as_str()
            .and_then(|name| FIELDS.iter().find(|&&candidate| candidate == name))
            .ok_or_else(|| Fault::Rule("INVALID_INPUT", json!({"valid_fields":FIELDS})))?;
        fields.insert(name);
    }
    if !fields.is_empty() {
        fields.extend(["id", "key", "revision"]);
    }
    Ok(fields)
}

fn parse_include_archived(args: &Value) -> Result<bool, Fault> {
    match args.get("include_archived") {
        None => Ok(true),
        Some(value) => value.as_bool().ok_or_else(|| {
            Fault::Rule(
                "INVALID_INPUT",
                json!({"field":"include_archived","expected":"boolean"}),
            )
        }),
    }
}

pub async fn list(db: &mut PgConnection, p: &str, args: &Value) -> CommandResult {
    let triage = args.get("triage_id").map(id).transpose()?;
    let key = args
        .get("key")
        .map(|v| string(v, 4000, false))
        .transpose()?;
    let fields = requested_fields(args)?;
    let include_archived = parse_include_archived(args)?;
    if let Some(triage) = triage {
        group(db, p, triage).await?;
    }
    let query = format!(
        "SELECT {GROUP_FIELDS} FROM checklist.triages g WHERE project_id=$1
        AND ($2::text IS NULL OR id=$2) AND ($3::text IS NULL OR lower(key)=lower($3))
        AND ($4 OR NOT archived)
        ORDER BY storage_order"
    );
    let rows: Vec<Value> = sqlx::query_scalar(sqlx::AssertSqlSafe(query))
        .bind(p)
        .bind(triage)
        .bind(key)
        .bind(include_archived || triage.is_some() || key.is_some())
        .fetch_all(&mut *db)
        .await?;
    if key.is_some() && rows.len() > 1 {
        let matches: Vec<_> = rows
            .iter()
            .map(|row| json!({"id":row["id"],"key":row["key"],"title":row["name"]}))
            .collect();
        return Err(Fault::Rule("AMBIGUOUS_GROUP", json!({"matches":matches})));
    }
    let mut groups = Vec::with_capacity(rows.len());
    for row in rows {
        groups.push(project_group(db, p, row, &fields).await?);
    }
    Ok(json!({"groups":groups}))
}
