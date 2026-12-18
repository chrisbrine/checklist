mod details;
use checklist_store_core::Error;
use checklist_store_projects::detail::{COMPACT, Detail};
use checklist_store_projects::{CommandResult, Fault, id, string};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::OnceLock;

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
const ORCHESTRATION_FIELDS: &[&str] = &[
    "orchestration",
    "orchestration_connection",
    "active_attention",
    "orchestrator",
    "plan",
];
const MEMBER_FIELDS: &[&str] = &[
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
];

static GROUP_SQL: OnceLock<String> = OnceLock::new();
static TRIAGE_ROWS_SQL: OnceLock<String> = OnceLock::new();

fn group_sql() -> &'static str {
    GROUP_SQL.get_or_init(|| {
        format!("SELECT {GROUP_FIELDS} FROM checklist.triages g WHERE project_id=$1 AND id=$2")
    })
}

fn triage_rows_sql() -> &'static str {
    TRIAGE_ROWS_SQL.get_or_init(|| {
        format!(
            "SELECT {GROUP_FIELDS} FROM checklist.triages g WHERE project_id=$1
        AND ($2::text IS NULL OR id=$2) AND ($3::text IS NULL OR lower(key)=lower($3))
        AND ($4 OR NOT archived)
        ORDER BY storage_order"
        )
    })
}

pub async fn group(db: &mut PgConnection, p: &str, triage: &str) -> Result<Value, Error> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(group_sql()))
        .bind(p)
        .bind(triage)
        .fetch_optional(db)
        .await?
        .ok_or(Error::NotFound)
}

pub async fn project_view(db: &mut PgConnection, p: &str, triage: &str) -> CommandResult {
    let group = group(db, p, triage).await?;
    project_groups(db, p, vec![group], &BTreeSet::new())
        .await?
        .into_iter()
        .next()
        .ok_or_else(|| Error::Conflict.into())
}

#[derive(sqlx::FromRow)]
struct Member {
    triage: String,
    task: String,
    data: Value,
    status: Option<String>,
    category: Option<String>,
    name: Option<String>,
    active: bool,
}

struct Sections {
    orchestration: bool,
    members: bool,
    history: bool,
    batches: bool,
}

impl Sections {
    fn from_fields(fields: &BTreeSet<&str>) -> Self {
        let wants = |name: &str| fields.is_empty() || fields.contains(name);
        Self {
            orchestration: ORCHESTRATION_FIELDS.iter().any(|name| wants(name)),
            members: MEMBER_FIELDS.iter().any(|name| wants(name)),
            history: wants("membership_history"),
            batches: wants("batches"),
        }
    }
}

async fn project_groups(
    db: &mut PgConnection,
    p: &str,
    mut rows: Vec<Value>,
    fields: &BTreeSet<&str>,
) -> Result<Vec<Value>, Fault> {
    if rows.is_empty() {
        return Ok(rows);
    }
    let ids: Vec<String> = rows
        .iter()
        .map(|row| Ok(row["id"].as_str().ok_or(Error::Conflict)?.to_owned()))
        .collect::<Result<_, Error>>()?;
    let id_refs: Vec<&str> = ids.iter().map(String::as_str).collect();
    let sections = Sections::from_fields(fields);
    let mut loaded = details::fetch(db, p, &id_refs, &sections).await?;
    for (result, triage) in rows.iter_mut().zip(ids.iter()) {
        apply_group(result, triage, fields, &sections, &mut loaded)?;
    }
    Ok(rows)
}

fn apply_group(
    result: &mut Value,
    triage: &str,
    fields: &BTreeSet<&str>,
    sections: &Sections,
    loaded: &mut details::Loaded,
) -> Result<(), Fault> {
    let wants = |name: &str| fields.is_empty() || fields.contains(name);
    if wants("phase") && result.get("phase").is_none() {
        result["phase"] = Value::Null;
    }
    result["phase_requires_selection"] = json!(false);
    result["phase_source"] = json!(if result["phase"].is_null() {
        "none"
    } else {
        "history_label"
    });
    details::apply_loaded(result, triage, sections, loaded)?;
    if wants("member_warnings") {
        result["member_warnings"] = json!([]);
    }
    if !fields.is_empty() {
        result
            .as_object_mut()
            .ok_or(Error::Conflict)?
            .retain(|key, _| fields.contains(key.as_str()));
    }
    Ok(())
}

/// The compact `triage_list` row (CL-639): identity, label, plan or orchestrator, derived
/// status and member counts. Members, history, batches and purpose stay in full rows.
const COMPACT_FIELDS: [&str; 12] = [
    "id",
    "key",
    "revision",
    "name",
    "archived",
    "plan",
    "orchestrator",
    "status_name",
    "status_category",
    "member_count",
    "member_counts_by_status",
    "active_attention",
];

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
    let mut fields = requested_fields(args)?;
    let detail = Detail::parse(args.get("detail_level"))?;
    let compact = detail.compact(!fields.is_empty());
    if compact {
        fields.extend(COMPACT_FIELDS);
    }
    let include_archived = parse_include_archived(args)?;
    let rows = fetch_triage_rows(db, p, triage, key, include_archived).await?;
    let groups = project_groups(db, p, rows, &fields).await?;
    if compact {
        return Ok(json!({"groups":groups,"detail_level":COMPACT}));
    }
    Ok(json!({"groups":groups}))
}

async fn fetch_triage_rows(
    db: &mut PgConnection,
    p: &str,
    triage: Option<&str>,
    key: Option<&str>,
    include_archived: bool,
) -> Result<Vec<Value>, Fault> {
    if let (Some(triage), Some(_)) = (triage, key) {
        group(db, p, triage).await?;
    }
    let rows: Vec<Value> = sqlx::query_scalar(sqlx::AssertSqlSafe(triage_rows_sql()))
        .bind(p)
        .bind(triage)
        .bind(key)
        .bind(include_archived || triage.is_some() || key.is_some())
        .fetch_all(&mut *db)
        .await?;
    if triage.is_some() && key.is_none() && rows.is_empty() {
        return Err(Error::NotFound.into());
    }
    if key.is_some() && rows.len() > 1 {
        let matches: Vec<_> = rows
            .iter()
            .map(|row| json!({"id":row["id"],"key":row["key"],"title":row["name"]}))
            .collect();
        return Err(Fault::Rule("AMBIGUOUS_GROUP", json!({"matches":matches})));
    }
    Ok(rows)
}

#[cfg(test)]
mod sql_tests {
    use super::*;

    #[test]
    fn triage_sql_is_built_once_with_the_fields_expanded() {
        for build in [group_sql, triage_rows_sql] {
            let sql = build();
            assert!(std::ptr::eq(sql, build()));
            assert!(!sql.contains("{GROUP_FIELDS}"));
            assert!(sql.starts_with(&format!("SELECT {GROUP_FIELDS} FROM checklist.triages g")));
        }
        assert!(triage_rows_sql().ends_with("ORDER BY storage_order"));
    }
}
