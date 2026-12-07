use super::{Attempt, Fault, Result, Work, arg_revision, attempts, id};
use checklist_store_core::Error;
use serde_json::{Value, json};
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
        return Err(Fault::Rule(
            "STALE_CLAIM",
            json!({"current_attempt_id": work.ticket["active_attempt_id"]}),
        ));
    }
    if !matches!(
        args["action"].as_str(),
        Some("confirm_stopped_revoke" | "mark_uncertain")
    ) {
        return Err(Error::InvalidInput.into());
    }
    let (reference, observation) = observation(db, work, args, &attempt).await?;
    if attempt.state == "released"
        && observation["released_attempt_ids"]
            .as_array()
            .is_some_and(|ids| ids.iter().any(|id| id == &attempt.id))
    {
        return Ok(
            json!({"attempt_id":attempt.id,"state":"released","observation_ref":reference,
            "task":work.ticket}),
        );
    }
    if attempt.state == "active"
        && observation["pending_attempt_ids"]
            .as_array()
            .is_some_and(|ids| ids.iter().any(|id| id == &attempt.id))
    {
        return Err(Fault::Rule(
            "NATIVE_CLOSURE_PENDING",
            json!({"attempt_id":attempt.id,"state":"release_pending","observation_ref":reference,
                "blocked_on":attempt.details["native_closure_blocker"]}),
        ));
    }
    Err(unproved(&attempt, "host_process_and_registry_closure"))
}

async fn observation<'a>(
    db: &mut PgConnection,
    work: &Work<'_>,
    args: &Value,
    attempt: &'a Attempt,
) -> Result<(&'a str, Value)> {
    let (Some(session), Some(generation)) = (attempt.session.as_deref(), attempt.generation) else {
        return Err(unproved(attempt, "native_conversation_binding"));
    };
    let missing = || unproved(attempt, "host_process_and_registry_closure");
    let reference = attempt.details["native_closure_ref"]
        .as_str()
        .or_else(|| attempt.details["native_closure_pending"].as_str())
        .ok_or_else(missing)?;
    if args
        .get("observation_ref")
        .is_some_and(|claimed| claimed != reference)
        || !attempt.same_store(work.generation)
    {
        return Err(missing());
    }
    let details: Value = sqlx::query_scalar(include_str!("trusted_closure.sql"))
        .bind(work.project)
        .bind(session)
        .bind(reference)
        .bind(generation)
        .bind(attempt.details["installation"].as_str())
        .bind(attempt.details["execution_domain"].as_str())
        .fetch_optional(db)
        .await?
        .ok_or_else(missing)?;
    Ok((reference, details))
}

fn unproved(attempt: &Attempt, missing_capability: &str) -> Fault {
    Fault::Rule(
        "NATIVE_CLOSURE_UNPROVEN",
        json!({"attempt_id":attempt.id,"state":"unknown","missing_capability":missing_capability}),
    )
}
