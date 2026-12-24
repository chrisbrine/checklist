use checklist_store_communication::records::{MESSAGE_JOINS, MESSAGE_SUBJECT, SUBJECT_JOINS};
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::sync::OnceLock;

static QUERY: OnceLock<String> = OnceLock::new();

fn query() -> &'static str {
    QUERY.get_or_init(|| {
        include_str!("native_recovery.sql")
            .replacen("MESSAGE_SUBJECT", MESSAGE_SUBJECT, 1)
            .replacen("MESSAGE_JOINS", MESSAGE_JOINS, 1)
            .replacen("{SUBJECT_JOINS}", SUBJECT_JOINS, 1)
    })
}

/// Summarize verified resumptions and any earlier-session Triage notice (CL-821).
pub(in crate::communication) async fn native_recovery(
    db: &mut PgConnection,
    p: &str,
    (sid, g): (&str, i64),
    triage: &Value,
) -> Result<Vec<Value>, Error> {
    let orch = if triage["orchestration_connection"] == "recovery_required" {
        triage.clone()
    } else {
        Value::Null
    };
    let q = sqlx::query_scalar(query()).bind(p).bind(sid).bind(g);
    let mut rows: Vec<Value> = q.bind(orch).fetch_all(db).await?;
    if triage["held_by_earlier_session"] == true {
        let e = triage["earlier_session_id"].as_str().unwrap_or("");
        let t = triage["triage_id"].as_str().unwrap_or("");
        rows.push(
            json!({"summary_id": format!("earlier_session:{e}:{t}"), "project_id": p,
            "session_id": sid, "earlier_session_id": triage["earlier_session_id"],
            "claims_restored": false, "reading_is_acknowledgment": false, "authority_moved": false,
            "released_claims": [], "recovery_required_orchestrations": [], "fenced_notices": [],
            "earlier_session_orchestrations": [triage]}),
        );
    }
    Ok(rows)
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
