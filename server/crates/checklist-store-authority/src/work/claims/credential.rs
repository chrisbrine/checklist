use super::{Result, Work, arg_revision, attempts, id};
use crate::admission::{CommandId, read_receipt_payload};
use checklist_store_claim_stale::{
    credential_reply, credential_stale_fault, matches_owner_attempt, parse_credential_args,
};
use checklist_store_core::Error;
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

pub(in crate::work) async fn recover_credential(
    db: &mut PgConnection,
    work: &Work<'_>,
    args: &Value,
) -> Result<Value> {
    let proof = work.actor.proof.ok_or(Error::Unauthorized)?;
    let attempt_id = id(&args["attempt_id"])?;
    let (raw_original, rev) = parse_credential_args(args)?;
    let receipt = original_claim(db, work, raw_original.parse()?, proof).await?;
    if receipt["id"] != attempt_id || receipt["task"]["id"] != work.task {
        return Err(Error::Unauthorized.into());
    }
    let current = &work.ticket["active_attempt_id"];
    if current != attempt_id {
        return Err(credential_stale_fault(
            &work.ticket,
            work.task,
            current,
            None,
            None,
        ));
    }
    let att = attempts::load(db, work.project, attempt_id).await?;
    let same_store = att.same_store(work.generation);
    let same_pr = att.principal.as_deref() == Some(&work.actor.principal);
    if !matches_owner_attempt(
        (
            &att.task,
            work.task,
            &att.state,
            att.principal.as_deref(),
            &work.actor.principal,
        ),
        (
            att.parent.is_some(),
            att.session.is_some(),
            att.token_verifier.is_some(),
            same_store,
        ),
        (att.revision, rev),
    ) {
        return Err(credential_stale_fault(
            &work.ticket,
            work.task,
            current,
            Some(att.revision),
            Some((&att.state, same_store, att.session.is_some(), same_pr)),
        ));
    }
    arg_revision(args, &work.ticket)?;
    let token = attempts::rotate(db, work.project, &att).await?;
    Ok(credential_reply(
        (&att.id, work.project, work.task, att.revision, &att.state),
        token,
    ))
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
