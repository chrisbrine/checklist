use super::*;
pub(super) async fn normalize(
    db: &mut PgConnection,
    work: &Review<'_>,
    evidence: &mut Value,
    attempt: &attempts::Attempt,
    policy: &Value,
) -> Result<()> {
    let kind = manifest::kind(evidence).map_err(invalid)?;
    match kind {
        "decision" => {
            let assigned_owner: bool = sqlx::query_scalar(
                "SELECT assigned_owner FROM checklist.tickets WHERE project_id=$1 AND id=$2",
            )
            .bind(work.project)
            .bind(work.task)
            .fetch_one(&mut *db)
            .await?;
            if !(work.ticket["kind"] == "question"
                || (assigned_owner && policy["allow_human_decision_evidence"] == true))
            {
                return Err(bad("evidence_manifest.kind", DECISION));
            }
            let decision = text(&evidence["decision"], "text", 64_000)?;
            evidence["decision"] = json!({"text":decision,"sha256":Digest::hash(decision.as_bytes()),
                "origin":work.actor.origin(),"actor":work.actor.principal});
        }
        "source" => {
            let capture = text(&evidence["source_capture"], "capture_id", 512)?;
            let record = capture_record(db, work, &attempt.id, capture).await?;
            if record["format"] == checklist_store_native::source_capture::FORMAT {
                checklist_store_native::source_capture::validate_binding(
                    &record,
                    attempt.session.as_deref(),
                    attempt.generation,
                    &attempt.details,
                )
                .map_err(source_capture_fault)?;
                checklist_store_native::source_capture::validate_submission(
                    &evidence["source_capture"],
                    &record,
                )
                .map_err(source_capture_fault)?;
            }
            evidence["source_capture"] = record;
        }
        _ => {}
    }
    evidence["kind"] = json!(kind);

    Ok(())
}

const DECISION: &str = "artifact or source; decision needs a question ticket, or an owner-assigned ticket whose policy allows human decision evidence";
