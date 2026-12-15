use checklist_store_communication::records::{MESSAGE_JOINS, MESSAGE_SUBJECT, SUBJECT_JOINS};
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::sync::OnceLock;

static QUERY: OnceLock<String> = OnceLock::new();

/// `native_recovery.sql` with its fragments expanded once.
fn query() -> &'static str {
    QUERY.get_or_init(|| {
        include_str!("native_recovery.sql")
            .replacen("MESSAGE_SUBJECT", MESSAGE_SUBJECT, 1)
            .replacen("MESSAGE_JOINS", MESSAGE_JOINS, 1)
            .replacen("{SUBJECT_JOINS}", SUBJECT_JOINS, 1)
    })
}

/// Summarize the caller's latest verified resumption in the selected project.
/// `triage` is the caller's orchestration as `caller_orchestration` returned it.
pub(in crate::communication) async fn native_recovery(
    db: &mut PgConnection,
    project: &str,
    (session, generation): (&str, i64),
    triage: &Value,
) -> Result<Vec<Value>, Error> {
    let orchestration = if triage["orchestration_connection"] == "recovery_required" {
        triage.clone()
    } else {
        json!(null)
    };
    Ok(sqlx::query_scalar(query())
        .bind(project)
        .bind(session)
        .bind(generation)
        .bind(orchestration)
        .fetch_all(db)
        .await?)
}

#[cfg(test)]
#[test]
fn query_is_built_once_with_every_fragment_expanded() {
    let sql = query();
    assert!(std::ptr::eq(sql, query()));
    for placeholder in ["MESSAGE_SUBJECT", "MESSAGE_JOINS", "{SUBJECT_JOINS}"] {
        assert!(!sql.contains(placeholder), "{placeholder}");
    }
    assert!(sql.contains(MESSAGE_SUBJECT) && sql.contains(SUBJECT_JOINS));
}
