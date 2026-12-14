//! Resolve project-scoped task, epic, and triage keys wherever canonical IDs are accepted.

mod args;
pub use args::{resolve_args, resolve_args_for_method};

use crate::Fault;
use checklist_domain::identity::identifier_valid;
use serde_json::json;
use sqlx::PgConnection;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyKind {
    Task,
    Epic,
    Triage,
}

impl KeyKind {
    fn single_sql(self) -> &'static str {
        match self {
            Self::Task => {
                "SELECT id::text FROM checklist.tickets WHERE project_id=$1 AND (id=$2 OR key=$2) ORDER BY (id=$2) DESC LIMIT 2"
            }
            Self::Epic => {
                "SELECT id::text FROM checklist.epics WHERE project_id=$1 AND (id=$2 OR key=$2) ORDER BY (id=$2) DESC LIMIT 2"
            }
            Self::Triage => {
                "SELECT id::text FROM checklist.triages WHERE project_id=$1 AND (id=$2 OR key=$2) ORDER BY (id=$2) DESC LIMIT 2"
            }
        }
    }

    fn multi_sql(self) -> &'static str {
        match self {
            Self::Task => {
                "SELECT id::text FROM checklist.tickets WHERE project_id=ANY($1::text[]) AND (id=$2 OR key=$2) ORDER BY (id=$2) DESC LIMIT 2"
            }
            Self::Epic => {
                "SELECT id::text FROM checklist.epics WHERE project_id=ANY($1::text[]) AND (id=$2 OR key=$2) ORDER BY (id=$2) DESC LIMIT 2"
            }
            Self::Triage => {
                "SELECT id::text FROM checklist.triages WHERE project_id=ANY($1::text[]) AND (id=$2 OR key=$2) ORDER BY (id=$2) DESC LIMIT 2"
            }
        }
    }
}

/// Resolve a canonical ID or project-scoped key (e.g. `HEIR-835`, `HEIR-E20`, `HEIR-T1`).
/// Unknown references return `NOT_FOUND` naming the offending input field.
pub async fn resolve_id(
    db: &mut PgConnection,
    project: &str,
    kind: KeyKind,
    field: &str,
    value: &str,
) -> Result<String, Fault> {
    check_ident(field, value)?;
    let rows: Vec<String> = sqlx::query_scalar(kind.single_sql())
        .bind(project)
        .bind(value)
        .fetch_all(db)
        .await?;
    pick_unique(rows, field, value)
}

/// Resolve an optional canonical ID or project-scoped key.
pub async fn resolve_opt(
    db: &mut PgConnection,
    project: &str,
    kind: KeyKind,
    field: &str,
    value: Option<&str>,
) -> Result<Option<String>, Fault> {
    match value {
        Some(raw) => Ok(Some(resolve_id(db, project, kind, field, raw).await?)),
        None => Ok(None),
    }
}

/// Resolve a canonical ID or key across one or more authorized projects.
pub async fn resolve_in_projects(
    db: &mut PgConnection,
    projects: &[&str],
    kind: KeyKind,
    field: &str,
    value: &str,
) -> Result<String, Fault> {
    check_ident(field, value)?;
    let rows: Vec<String> = sqlx::query_scalar(kind.multi_sql())
        .bind(projects)
        .bind(value)
        .fetch_all(db)
        .await?;
    pick_unique(rows, field, value)
}

/// Resolve a task ID/key and require it to be non-purged in `project`.
pub async fn resolve_live_task(
    db: &mut PgConnection,
    project: &str,
    field: &str,
    value: &str,
) -> Result<String, Fault> {
    let resolved = resolve_id(db, project, KeyKind::Task, field, value).await?;
    let ok: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.tickets WHERE project_id=$1 AND id=$2 AND NOT purged)",
    )
    .bind(project)
    .bind(&resolved)
    .fetch_one(db)
    .await?;
    if !ok {
        return Err(Fault::Rule("NOT_FOUND", json!({"field": field})));
    }
    Ok(resolved)
}

pub fn raw_str<'a>(field: &str, value: &'a serde_json::Value) -> Result<&'a str, Fault> {
    value
        .as_str()
        .ok_or_else(|| Fault::Rule("INVALID_INPUT", json!({"field": field})))
}

pub fn check_ident(field: &str, value: &str) -> Result<(), Fault> {
    if !identifier_valid(value) {
        return Err(Fault::Rule("INVALID_INPUT", json!({"field": field})));
    }
    Ok(())
}

fn pick_unique(mut rows: Vec<String>, field: &str, value: &str) -> Result<String, Fault> {
    if rows.is_empty() {
        return Err(Fault::Rule("NOT_FOUND", json!({"field": field})));
    }
    if rows.len() > 1 && rows[0] != value {
        return Err(Fault::Rule("CONFLICT", json!({"field": field})));
    }
    Ok(rows.remove(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_field_error(err: Fault, expected: &str, field: &str) {
        let Fault::Rule(code, details) = err else {
            panic!("expected {expected} naming {field}, got {err:?}");
        };
        assert_eq!(code, expected);
        assert_eq!(details, json!({"field": field}));
    }

    #[test]
    fn pick_unique_names_field_on_missing_or_ambiguous_key() {
        let missing = pick_unique(Vec::new(), "epic_id", "HEIR-E20").unwrap_err();
        assert_field_error(missing, "NOT_FOUND", "epic_id");
        let ambiguous = pick_unique(vec!["id-1".into(), "id-2".into()], "task_id", "HEIR-835");
        assert_field_error(ambiguous.unwrap_err(), "CONFLICT", "task_id");
        assert_eq!(
            pick_unique(vec!["id-1".into(), "id-2".into()], "task_id", "id-1").unwrap(),
            "id-1"
        );
    }

    #[test]
    fn check_ident_names_field_on_malformed_reference() {
        assert!(check_ident("key", "HEIR-835").is_ok());
        for bad in ["", "bad\nkey", &"x".repeat(513)] {
            assert_field_error(check_ident("key", bad).unwrap_err(), "INVALID_INPUT", "key");
        }
    }

    #[test]
    fn entity_kind_maps_all_project_keyed_entities() {
        assert_eq!(args::entity_kind(Some("task")), Some(KeyKind::Task));
        assert_eq!(args::entity_kind(Some("ticket")), Some(KeyKind::Task));
        assert_eq!(args::entity_kind(Some("epic")), Some(KeyKind::Epic));
        assert_eq!(args::entity_kind(Some("triage")), Some(KeyKind::Triage));
        assert_eq!(args::entity_kind(Some("project")), None);
        assert_eq!(args::entity_kind(None), None);
    }
}
