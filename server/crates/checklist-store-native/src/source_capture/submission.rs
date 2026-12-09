use super::stale;
use checklist_store_projects::{Fault, ReadError};
use serde_json::{Value, json};
use sqlx::PgConnection;

/// Registration records the locked ticket's acceptance revision. The upload's
/// ticket revision also binds submissions that omit the acceptance revision.
pub async fn bind_capture_revision(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    capture: &Value,
    (current, acceptance): (i64, i64),
    explicit: bool,
) -> Result<(), Fault> {
    let captured: Option<i64> = sqlx::query_scalar(
        "SELECT u.ticket_revision FROM checklist.uploads u JOIN checklist.objects o ON o.id=u.object_id
         WHERE o.project_id=$1 AND o.ticket_id=$2 AND o.id=$3 AND u.state='published'
           AND u.previous_object_id IS NULL AND u.issuer_id=$4",
    )
    .bind(project)
    .bind(task)
    .bind(super::uuid(&capture["archive_object_id"])?)
    .bind(capture["session_id"].as_str())
    .fetch_optional(db)
    .await?
    .flatten();
    let recorded = capture["acceptance_revision"].as_i64();
    // Older captures can prove the revision through an unchanged ticket or through
    // the initial acceptance revision, which means acceptance was never edited.
    let legacy_current = recorded.is_none() && (captured == Some(current) || acceptance == 1);
    if recorded != Some(acceptance) && !legacy_current {
        return Err(Fault::stale_evidence(
            "acceptance_changed",
            json!({"acceptance_revision":acceptance}),
            json!({"acceptance_revision":recorded,"capture_id":capture["capture_id"]}),
            "Take a fresh capture.",
        ));
    }
    if !explicit && captured != Some(current) {
        return Err(Fault::stale_evidence(
            "capture_ticket_revision_changed",
            json!({"ticket_revision":current}),
            json!({"ticket_revision":captured,"capture_id":capture["capture_id"]}),
            "Read task_context and submit evidence for its current acceptance revision.",
        ));
    }
    Ok(())
}

pub fn validate_binding(
    capture: &Value,
    session: Option<&str>,
    generation: Option<i64>,
    attempt: &Value,
) -> Result<(), ReadError> {
    let expected = json!({"session_id":session,"authorization_generation":generation,
        "workspace_id":attempt["workspace_id"],"workspace_revision":attempt["workspace_revision"]});
    let actual = json!({"session_id":capture["session_id"],"authorization_generation":capture["authorization_generation"],
        "workspace_id":capture["workspace_id"],"workspace_revision":capture["workspace_revision"]});
    if expected != actual {
        return Err(stale("capture_binding_changed", expected, actual));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_requires_the_current_session_and_workspace_binding() {
        let capture = json!({"session_id":"worker","authorization_generation":1,
            "workspace_id":"workspace","workspace_revision":1});
        validate_binding(&capture, Some("worker"), Some(1), &capture).unwrap();
        let mut workspace = capture.clone();
        workspace["workspace_revision"] = json!(2);
        let Err(ReadError::Rule("EVIDENCE_STALE", details)) =
            validate_binding(&capture, Some("worker"), Some(1), &workspace)
        else {
            panic!("a previous workspace binding must be refused");
        };
        assert_eq!(details["reason"], "capture_binding_changed");
        assert_eq!(details["expected"]["workspace_revision"], 2);
        assert_eq!(details["actual"]["workspace_revision"], 1);
        assert!(details["next_step"].is_string());
        assert!(validate_binding(&capture, Some("other-worker"), Some(1), &capture).is_err());
        assert!(validate_binding(&capture, Some("worker"), Some(2), &capture).is_err());
    }
}
