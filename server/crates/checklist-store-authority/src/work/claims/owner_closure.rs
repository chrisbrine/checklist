use super::{Attempt, Result, Work, arg_revision, attempts, checkpoint_details, id};
use checklist_store_claim_stale::{
    check_closure_action, closure_observation_ref, closure_reply, revision_mismatch_fault, unproved,
};
use checklist_store_core::Error;
use serde_json::Value;
use sqlx::PgConnection;

/// The host observation route owns release, because it fences the verified
/// native generation and all of its projects in one transaction.
pub(super) async fn recover(db: &mut PgConnection, work: &Work<'_>, args: &Value) -> Result<Value> {
    arg_revision(args, &work.ticket)?;
    let attempt = attempts::load(db, work.project, id(&args["attempt_id"])?).await?;
    if attempt.task != work.task {
        return Err(Error::NotFound.into());
    }
    if args["expected_attempt_revision"].as_i64() != Some(attempt.revision) {
        let snap = checkpoint_details::stale_snapshot(work, &attempt);
        return Err(revision_mismatch_fault(db, &work.ticket, work.task, &snap).await?);
    }
    check_closure_action(args)?;
    let (reference, observation) = observation(db, work, args, &attempt).await?;
    closure_reply(
        &work.ticket,
        (
            &attempt.id,
            &attempt.state,
            &attempt.details["native_closure_blocker"],
        ),
        reference,
        &observation,
    )
}

async fn observation<'a>(
    db: &mut PgConnection,
    work: &Work<'_>,
    args: &Value,
    attempt: &'a Attempt,
) -> Result<(&'a str, Value)> {
    let (Some(session), Some(generation)) = (attempt.session.as_deref(), attempt.generation) else {
        return Err(unproved(&attempt.id, "native_conversation_binding"));
    };
    let reference = closure_observation_ref(
        args,
        &attempt.id,
        &attempt.details,
        attempt.same_store(work.generation),
    )?;
    let details: Value = sqlx::query_scalar(include_str!("trusted_closure.sql"))
        .bind(work.project)
        .bind(session)
        .bind(reference)
        .bind(generation)
        .bind(attempt.details["installation"].as_str())
        .bind(attempt.details["execution_domain"].as_str())
        .fetch_optional(db)
        .await?
        .ok_or_else(|| unproved(&attempt.id, "host_process_and_registry_closure"))?;
    Ok((reference, details))
}
