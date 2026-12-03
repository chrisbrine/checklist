use super::*;
pub(super) async fn normalize(
    db: &mut PgConnection,
    work: &Review<'_>,
    evidence: &mut Value,
    attempt: &attempts::Attempt,
    policy: &Value,
) -> Result<()> {
    let kind = evidence["kind"]
        .as_str()
        .unwrap_or(if evidence.get("source_capture").is_some() {
            "source"
        } else {
            "artifact"
        })
        .to_owned();
    match kind.as_str() {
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
                || !input(array(evidence, "artifact_refs", 1_000))?.is_empty()
                || evidence.get("source_capture").is_some()
            {
                return Err(Fault::code("INVALID_INPUT"));
            }
            let decision = text(&evidence["decision"], "text", 64_000)?;
            evidence["decision"] = json!({"text":decision,"sha256":Digest::hash(decision.as_bytes()),
                "origin":work.actor.origin(),"actor":work.actor.principal});
        }
        "artifact"
            if evidence.get("source_capture").is_none() && evidence.get("decision").is_none() => {}
        "source" if evidence.get("decision").is_none() => {
            let capture = text(&evidence["source_capture"], "capture_id", 512)?;
            let record = capture_record(db, work, &attempt.id, capture).await?;
            if record["format"] == checklist_store_native::source_capture::FORMAT {
                checklist_store_native::source_capture::validate_submission(
                    &evidence["source_capture"],
                    &record,
                )
                .map_err(source_capture_fault)?;
            }
            evidence["source_capture"] = record;
        }
        _ => return Err(Fault::code("INVALID_INPUT")),
    }
    evidence["kind"] = json!(kind);

    Ok(())
}
