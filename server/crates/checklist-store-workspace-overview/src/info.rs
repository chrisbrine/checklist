use checklist_domain::{
    protocol::ReadQuery,
    retention_records::{ArchivePolicy, Preset},
};
use checklist_store_core::Error;
use checklist_store_workspace_queries::SelectionAudience;
use checklist_wire_overview::ProjectInfo;
use serde_json::{Value, json};
use sqlx::{PgConnection, types::Json};

const MAX_DISPLAY_STRINGS: usize = 64;
const MAX_DISPLAY_CHARS: usize = 256;

#[derive(sqlx::FromRow)]
struct RawInfoRow {
    base: Json<Value>,
    key_prefix: String,
    symbol: Option<String>,
    origin: Option<String>,
    policy: Json<Value>,
    closed_days: i32,
    closed_purge_enabled: bool,
    done_evidence_enabled: bool,
    archive_storage: Option<Json<Value>>,
}

pub async fn project_detail(
    db: &mut PgConnection,
    project: &str,
    query: &ReadQuery,
    audience: SelectionAudience,
    workspace_label: Option<String>,
    effective_policy: fn(&Value, &str) -> Value,
) -> Result<Value, Error> {
    let info = query.get("view") == Some("info");
    let more = query.get("more") == Some("1");
    if (query.has("view") && !info) || (query.has("more") && !more) || (info && more) {
        return Err(Error::InvalidInput);
    }
    if info {
        return project_info_detail(db, project, audience, workspace_label, effective_policy).await;
    }
    let sql = if more {
        include_str!("projects_detail_more.sql")
    } else {
        include_str!("projects_detail.sql")
    };
    let raw: Value = sqlx::query_scalar(sql)
        .bind(project)
        .fetch_optional(db)
        .await?
        .ok_or(Error::NotFound)?;
    wrap_project_info(serde_json::from_value(raw).map_err(|_| Error::Conflict)?)
}

async fn project_info_detail(
    db: &mut PgConnection,
    project: &str,
    audience: SelectionAudience,
    workspace_label: Option<String>,
    effective_policy: fn(&Value, &str) -> Value,
) -> Result<Value, Error> {
    let row: RawInfoRow = sqlx::query_as(include_str!("sql/projects_detail_info.sql"))
        .bind(project)
        .fetch_optional(&mut *db)
        .await?
        .ok_or(Error::NotFound)?;
    let mut item: ProjectInfo = serde_json::from_value(row.base.0).map_err(|_| Error::Conflict)?;
    let policy = effective_policy(&row.policy.0, "work");

    item.key_prefix = non_empty_trimmed(&row.key_prefix);
    item.symbol = row
        .symbol
        .as_deref()
        .and_then(non_empty_trimmed)
        .filter(|value| checklist_wire_overview::symbol_valid(value));
    item.required_gates = Some(format_required_gates(&policy));
    item.overrides = Some(format_overrides(&policy));

    if audience == SelectionAudience::Owner {
        item.origin = Some(format_origin(row.origin.as_deref()));
        item.workspace_label = workspace_label.as_deref().and_then(sanitize_display);
        item.cleanup = Some(format_cleanup(
            row.closed_days,
            row.closed_purge_enabled,
            row.done_evidence_enabled,
            row.archive_storage.as_ref().map(|v| &v.0),
        ));
    }

    wrap_project_info(item)
}

fn wrap_project_info(item: ProjectInfo) -> Result<Value, Error> {
    let encoded = serde_json::to_value(item).map_err(|_| Error::Conflict)?;
    Ok(json!({"schema_version": 1, "item": encoded}))
}

pub(crate) fn format_required_gates(policy: &Value) -> Vec<String> {
    policy["required_gates"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter_map(sanitize_display)
        .take(MAX_DISPLAY_STRINGS)
        .collect()
}

pub(crate) fn format_overrides(policy: &Value) -> Vec<String> {
    let mut lines = Vec::new();
    for entry in policy["task_kind_overrides"]
        .as_array()
        .into_iter()
        .flatten()
    {
        if let Some(line) = format_override_entry(entry) {
            lines.push(line);
        }
        if lines.len() >= MAX_DISPLAY_STRINGS {
            break;
        }
    }
    lines
}

fn format_override_entry(entry: &Value) -> Option<String> {
    let kind = entry.get("kind").and_then(Value::as_str)?;
    let mut parts = Vec::new();
    append_override_gates(entry, &mut parts);
    append_override_roles(entry, &mut parts);
    if entry.get("allow_human_decision_evidence") == Some(&Value::Bool(true)) {
        parts.push("human decision evidence allowed".to_owned());
    }
    let summary = if parts.is_empty() {
        format!("{kind}: custom rules")
    } else {
        format!("{kind}: {}", parts.join("; "))
    };
    sanitize_display(&summary)
}

fn append_override_gates(entry: &Value, parts: &mut Vec<String>) {
    let Some(gates) = entry.get("required_gates").and_then(Value::as_array) else {
        return;
    };
    let names: Vec<&str> = gates.iter().filter_map(Value::as_str).collect();
    if !names.is_empty() {
        parts.push(format!("gates {}", names.join(", ")));
    }
}

fn append_override_roles(entry: &Value, parts: &mut Vec<String>) {
    let Some(roles) = entry.get("roles").and_then(Value::as_object) else {
        return;
    };
    for (role, rule) in roles {
        let providers: Vec<&str> = rule["providers"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        if !providers.is_empty() {
            parts.push(format!("{role} {}", providers.join(", ")));
        }
    }
}

pub(crate) fn format_cleanup(
    closed_days: i32,
    closed_purge_enabled: bool,
    done_evidence_enabled: bool,
    archive_storage: Option<&Value>,
) -> Vec<String> {
    let mut lines = Vec::new();
    if closed_purge_enabled {
        let unit = if closed_days == 1 { "day" } else { "days" };
        lines.push(format!("Closed tickets purge after {closed_days} {unit}"));
    } else {
        lines.push("Closed ticket purge is off".to_owned());
    }
    lines.push(if done_evidence_enabled {
        "Managed evidence is deleted after Done".to_owned()
    } else {
        "Deleting managed evidence after Done is off".to_owned()
    });
    lines.push(format_archive_storage(archive_storage).to_owned());
    lines
}

fn format_archive_storage(archive: Option<&Value>) -> &'static str {
    let policy = match archive {
        None => ArchivePolicy::default(),
        Some(value) => match serde_json::from_value::<ArchivePolicy>(value.clone()) {
            Ok(policy) if policy.is_valid() => policy,
            _ => return "Archive storage policy is unavailable",
        },
    };
    match policy.preset {
        Preset::CleanLargeManagedOnArchive => "Clean large managed originals on archive",
        Preset::KeepOriginals => "Keep originals on archive",
    }
}

pub(crate) fn format_origin(raw: Option<&str>) -> String {
    match raw.and_then(non_empty_trimmed).as_deref() {
        None | Some("human_ui") => "Created in Checklist".to_owned(),
        Some("move_import") | Some("import") => "Imported".to_owned(),
        Some("agent") => "Created by an agent".to_owned(),
        Some(_) => "Created in Checklist".to_owned(),
    }
}

fn non_empty_trimmed(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn sanitize_display(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|ch| *ch != '\0')
        .take(MAX_DISPLAY_CHARS)
        .collect();
    (!cleaned.is_empty()).then_some(cleaned)
}
