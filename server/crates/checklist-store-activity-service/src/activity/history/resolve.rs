use checklist_domain::identity::identifier_valid;
use checklist_store_core::Error;
use checklist_store_projects::{
    ReadError,
    keys::{KeyKind, check_ident, resolve_id},
};
use serde_json::{Value, json};
use sqlx::PgConnection;

pub(super) fn validate_subject(project: &str, mode: &str, id: &str) -> Result<(), ReadError> {
    if !identifier_valid(project) {
        return Err(Error::InvalidInput.into());
    }
    match mode {
        "task" => check_ident("task_id", id)?,
        "triage" => check_ident("triage_id", id)?,
        "epic" => check_ident("epic_id", id)?,
        _ if !identifier_valid(id) => return Err(Error::InvalidInput.into()),
        _ => {}
    }
    Ok(())
}

pub(super) async fn resolve_and_subject(
    db: &mut PgConnection,
    mode: &str,
    project: &str,
    id: &str,
    coverage: &super::Coverage,
) -> Result<(String, Value, Option<i64>), ReadError> {
    let resolved = resolve_history_subject(db, mode, project, id).await?;
    let actual = resolved.unwrap_or_else(|| id.to_owned());
    let (subject, revision) = super::subject(db, mode, project, &actual, coverage)
        .await
        .map_err(|error| {
            if matches!(error, Error::NotFound) && mode == "task" {
                ReadError::Rule("NOT_FOUND", json!({"field": "task_id"}))
            } else {
                error.into()
            }
        })?;
    Ok((actual, subject, revision))
}

async fn resolve_history_subject(
    db: &mut PgConnection,
    mode: &str,
    project: &str,
    id: &str,
) -> Result<Option<String>, ReadError> {
    let (kind, field) = match mode {
        "task" => (KeyKind::Task, "task_id"),
        "triage" => (KeyKind::Triage, "triage_id"),
        "epic" => (KeyKind::Epic, "epic_id"),
        _ => return Ok(None),
    };
    Ok(Some(resolve_id(db, project, kind, field, id).await?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_keyed_history_subject_names_its_field() {
        for (mode, field) in [
            ("task", "task_id"),
            ("triage", "triage_id"),
            ("epic", "epic_id"),
        ] {
            for bad in ["", "bad\nkey"] {
                match validate_subject("project", mode, bad) {
                    Err(ReadError::Rule("INVALID_INPUT", details)) => {
                        assert_eq!(details, json!({"field": field}));
                    }
                    other => panic!("expected INVALID_INPUT naming {field}, got {other:?}"),
                }
            }
        }
        assert!(matches!(
            validate_subject("", "task", ""),
            Err(ReadError::Auth(_))
        ));
        assert!(matches!(
            validate_subject("project", "conversation", ""),
            Err(ReadError::Auth(_))
        ));
    }
}
