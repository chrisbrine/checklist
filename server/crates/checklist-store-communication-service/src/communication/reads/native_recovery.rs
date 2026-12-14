use checklist_store_communication::records::{MESSAGE_JOINS, MESSAGE_SUBJECT, SUBJECT_JOINS};
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;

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
    let query = include_str!("native_recovery.sql")
        .replacen("MESSAGE_SUBJECT", MESSAGE_SUBJECT, 1)
        .replacen("MESSAGE_JOINS", MESSAGE_JOINS, 1)
        .replacen("{SUBJECT_JOINS}", SUBJECT_JOINS, 1);
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(query))
        .bind(project)
        .bind(session)
        .bind(generation)
        .bind(orchestration)
        .fetch_all(db)
        .await?)
}
