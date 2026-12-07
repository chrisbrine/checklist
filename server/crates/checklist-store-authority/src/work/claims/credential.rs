use super::{Fault, Result, Work, arg_revision, attempts, id};
use crate::admission::{CommandId, read_receipt_payload};
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

pub(in crate::work) async fn recover_credential(
    db: &mut PgConnection,
    work: &Work<'_>,
    args: &Value,
) -> Result<Value> {
    let proof = work.actor.proof.ok_or(Error::Unauthorized)?;
    let attempt_id = id(&args["attempt_id"])?;
    let original: CommandId = args["original_command_id"]
        .as_str()
        .ok_or(Error::InvalidInput)?
        .parse()?;
    let revision = args["expected_attempt_revision"]
        .as_i64()
        .filter(|rev| *rev > 0)
        .ok_or(Error::InvalidInput)?;
    let receipt = original_claim(db, work, original, proof).await?;
    if receipt["id"] != attempt_id || receipt["task"]["id"] != work.task {
        return Err(Error::Unauthorized.into());
    }
    let current = &work.ticket["active_attempt_id"];
    if current != attempt_id {
        return Err(stale(current, None));
    }
    let attempt = attempts::load(db, work.project, attempt_id).await?;
    if attempt.task != work.task
        || attempt.state != "active"
        || attempt.parent.is_some()
        || attempt.session.is_some()
        || attempt.principal.as_deref() != Some(&work.actor.principal)
        || attempt.token_verifier.is_none()
        || !attempt.same_store(work.generation)
        || attempt.revision != revision
    {
        return Err(stale(current, Some(attempt.revision)));
    }
    arg_revision(args, &work.ticket)?;
    let token = attempts::rotate(db, work.project, &attempt).await?;
    Ok(
        json!({"id":attempt.id,"project_id":work.project,"task_id":work.task,
        "revision":attempt.revision,"state":attempt.state,"claim_token":token}),
    )
}

fn stale(current: &Value, revision: Option<i64>) -> Fault {
    Fault::Rule(
        "STALE_CLAIM",
        json!({"current_attempt_id":current,"current_attempt_revision":revision}),
    )
}

async fn original_claim(
    db: &mut PgConnection,
    work: &Work<'_>,
    command: CommandId,
    proof: Uuid,
) -> Result<Value> {
    let (inline, payload): (Option<Value>, Option<Uuid>) =
        sqlx::query_as(include_str!("original_claim.sql"))
            .bind(work.project)
            .bind(&work.actor.principal)
            .bind(command.as_uuid())
            .bind(proof)
            .bind(work.generation.incarnation)
            .fetch_optional(&mut *db)
            .await?
            .ok_or(Error::Unauthorized)?;
    match (inline, payload) {
        (Some(value), None) => Ok(value),
        (None, Some(id)) => Ok(read_receipt_payload(db, id).await?),
        _ => Err(Error::ResultExpired.into()),
    }
}
