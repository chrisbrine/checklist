use super::*;
pub(super) async fn attempt(
    db: &mut PgConnection,
    work: &Work<'_>,
    args: &Value,
    proof: Option<&VerifiedFiles>,
) -> Result<Option<Attempt>> {
    recovery_input(args, work)?;
    if work.binding.is_some() && work.settings["policy"]["agent_rule_changes"] != "allowed" {
        return Err(Fault::code("POLICY_DENIED"));
    }
    let Some(attempt_id) = args.get("attempt_id").or_else(|| {
        work.ticket
            .get("active_attempt_id")
            .filter(|v| !v.is_null())
    }) else {
        return Ok(None);
    };
    let attempt = attempts::load(db, work.project, id(attempt_id)?).await?;
    if attempt.task != work.task {
        return Err(Fault::code("NOT_FOUND"));
    }
    if attempt.state != "active" {
        return Err(Fault::code("STALE_CLAIM"));
    }
    if !attempt.same_store(work.generation) {
        let proof = proof.ok_or_else(|| Fault::code("FILE_ACCESS_REQUIRED"))?;
        let prior = attempts::scopes(db, work.project, &attempt.id, false).await?;
        if !compatible_files(&prior, proof) {
            return Err(Fault::code("ROOT_MISMATCH"));
        }
    }
    Ok(Some(attempt))
}
fn compatible_files(prior: &Scopes, proof: &VerifiedFiles) -> bool {
    prior.files.is_empty()
        || (proof.files().len() == prior.files.len()
            && prior.files.iter().all(|old| {
                proof.files().iter().any(|file| {
                    file.storage_id == old.storage_id
                        && file.canonical_path == old.canonical_path
                        && file.access == old.access
                })
            }))
}
pub(super) async fn details(
    db: &mut PgConnection,
    work: &Work<'_>,
    attempt: &Attempt,
    args: &Value,
    recover: bool,
    reason: &str,
) -> Result<Value> {
    let details = if recover {
        if args["action"] != "confirm_stopped_revoke" {
            return Err(Fault::code("RECOVERY_REQUIRED"));
        }
        let observations = evidence_refs(args, "observation_refs")?;
        let file_state = evidence_refs(args, "file_state_refs")?;
        let details = json!({"recovery_reason":reason,"recovery_origin":work.actor.origin(),
            "recovered_by":work.actor.principal,"recovery_session_id":work.binding.as_ref().map(|b| b.session.as_str()),
            "stop_observation_refs":observations,"file_state_refs":file_state});
        stop_runs(db, work, attempt, args, &details).await?;
        details
    } else {
        attempts::require_no_source(db, work.project, attempt).await?;
        let mut details =
            json!({"reason":reason,"continuation":continuation(&attempt.phase, args)?});
        if args.get("final_report").is_some() {
            work.worker()?;
            let report = required_text(args, "final_report", 64000)?;
            details["final_report"] = json!(report);
            details["final_report_author"] = json!(work.actor.principal);
            details["final_report_origin"] = json!("agent");
            details["final_report_sha256"] =
                json!(checklist_domain::identity::Digest::hash(report.as_bytes()));
        }
        details
    };

    Ok(details)
}

fn continuation<'a>(phase: &str, args: &'a Value) -> Result<&'a str> {
    let review = phase == "review";
    match args.get("continuation") {
        None => Ok(if review { "review" } else { "queue" }),
        Some(value) => match (review, value.as_str()) {
            (true, Some("review")) => Ok("review"),
            (false, Some(next @ ("queue" | "changes_requested" | "blocked"))) => Ok(next),
            (_, Some("queue" | "changes_requested" | "blocked" | "review")) => {
                Err(Fault::code("INVALID_TRANSITION"))
            }
            _ => Err(Fault::code("INVALID_INPUT")),
        },
    }
}

/// An agent recovery names its action and reason before the attempt is
/// loaded, and its ticket revision must be current.
fn recovery_input(args: &Value, work: &Work<'_>) -> Result<()> {
    checklist_store_projects::require_arguments(args, &["action", "reason"])?;
    arg_revision(args, &work.ticket)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn omitted_continuation_preserves_phase_defaults() {
        let args = json!({});
        assert_eq!(continuation("implementation", &args).unwrap(), "queue");
        assert_eq!(continuation("review", &args).unwrap(), "review");
    }

    #[test]
    fn explicit_continuation_must_match_phase() {
        let queue = json!({"continuation":"queue"});
        let changes = json!({"continuation":"changes_requested"});
        let review = json!({"continuation":"review"});
        assert_eq!(
            continuation("implementation", &changes).unwrap(),
            "changes_requested"
        );
        assert!(matches!(
            continuation("review", &queue),
            Err(Fault::Rule("INVALID_TRANSITION", _))
        ));
        assert!(matches!(
            continuation("implementation", &review),
            Err(Fault::Rule("INVALID_TRANSITION", _))
        ));
    }
}
