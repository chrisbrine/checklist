use super::*;
use checklist_store_claim_stale::{attach_final_report, continuation, recovery_details_json};

pub(super) async fn attempt(
    db: &mut PgConnection,
    work: &Work<'_>,
    args: &Value,
    proof: Option<&VerifiedFiles>,
) -> Result<Option<Attempt>> {
    arg_revision(args, &work.ticket)?;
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
    let attempt = load_active_attempt(db, work, attempt_id).await?;
    if !attempt.same_store(work.generation) {
        verify_prior_store_files(db, work, &attempt, proof).await?;
    }
    Ok(Some(attempt))
}

async fn load_active_attempt(
    db: &mut PgConnection,
    work: &Work<'_>,
    attempt_id: &Value,
) -> Result<Attempt> {
    let attempt = attempts::load(db, work.project, id(attempt_id)?).await?;
    if attempt.task != work.task {
        return Err(Fault::code("NOT_FOUND"));
    }
    if attempt.state != "active" {
        return Err(super::checkpoint_details::stale_for_attempt(db, work, &attempt).await?);
    }
    Ok(attempt)
}

async fn verify_prior_store_files(
    db: &mut PgConnection,
    work: &Work<'_>,
    attempt: &Attempt,
    proof: Option<&VerifiedFiles>,
) -> Result<()> {
    let proof = proof.ok_or_else(|| Fault::code("FILE_ACCESS_REQUIRED"))?;
    let prior = attempts::scopes(db, work.project, &attempt.id, false).await?;
    if !compatible_files(&prior, proof) {
        return Err(Fault::code("ROOT_MISMATCH"));
    }
    Ok(())
}

fn compatible_files(prior: &Scopes, proof: &VerifiedFiles) -> bool {
    prior.files.is_empty()
        || (proof.files().len() == prior.files.len()
            && prior.files.iter().all(|old| {
                proof.files().iter().any(|f| {
                    f.storage_id == old.storage_id
                        && f.canonical_path == old.canonical_path
                        && f.access == old.access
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
        let details = recovery_details_json(
            (
                reason,
                work.actor.origin(),
                &work.actor.principal,
                work.binding.as_ref().map(|b| b.session.as_str()),
            ),
            observations,
            file_state,
        );
        stop_runs(db, work, attempt, args, &details).await?;
        details
    } else {
        attempts::require_no_source(db, work.project, attempt).await?;
        let mut details =
            json!({"reason":reason,"continuation":continuation(&attempt.phase, args)?});
        if args.get("final_report").is_some() {
            work.worker()?;
            let report = required_text(args, "final_report", 64000)?;
            let digest = checklist_domain::identity::Digest::hash(report.as_bytes()).to_string();
            attach_final_report(&mut details, report, &work.actor.principal, &digest);
        }
        details
    };

    Ok(details)
}
