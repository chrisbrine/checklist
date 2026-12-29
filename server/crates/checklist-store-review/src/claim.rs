//! Current review attempt bindings, claim tokens and claim transitions.

use checklist_store_claim_stale::review_auth::{auth_failure, check_live_top};
pub(crate) use checklist_store_claim_stale::review_auth::{load_owned_top, verify_binding_for};
pub(crate) use checklist_store_claim_stale::review_claim::lookup;
pub use checklist_store_claim_stale::review_claim::{
    Attempt, Binding, Claim, allowed, authorized, binding, load, validate_actor,
};
use checklist_store_core::Error;
use checklist_store_projects::{Actor, Fault, id};
use ring::hmac;
use serde_json::{Value, json};
use sqlx::PgConnection;

type Result<T> = std::result::Result<T, Fault>;

fn verify_token(raw: Option<&str>, verifier: Option<&[u8]>) -> bool {
    match (raw, verifier) {
        (Some(raw), Some(verifier)) if raw.len() == 64 => {
            let key = hmac::Key::new(hmac::HMAC_SHA256, raw.as_bytes());
            hmac::verify(&key, b"checklist.work.claim.v1", verifier).is_ok()
        }
        _ => false,
    }
}

pub async fn authenticate(
    db: &mut PgConnection,
    project: &str,
    claim: &Claim<'_>,
    args: &Value,
    phase: &str,
) -> Result<Attempt> {
    let attempt = load(db, project, id(&args["attempt_id"])?).await?;
    check_live_top(db, claim, &attempt, None, (phase, false)).await?;
    let live = if claim.actor.proof.is_some() {
        None
    } else {
        Some(verify_binding_for(db, (project, claim.task), claim.ticket, claim.actor, true).await?)
    };
    let token = checklist_store_core::effective_claim_token(
        args["claim_token"].as_str(),
        claim.actor.proof.is_some(),
    );
    let verified = verify_token(token.as_deref(), attempt.verifier.as_deref());
    if !attempt.owned_by(claim.actor, live.as_ref()) || !verified {
        return Err(auth_failure(db, claim, &attempt, live.as_ref()).await);
    }
    if !attempt.details["pending_policy_revision"].is_null() {
        return Err(Fault::policy_ack_required(&attempt.details));
    }
    Ok(attempt)
}

pub async fn finish(
    db: &mut PgConnection,
    project: &str,
    a: &Attempt,
    state: &str,
    details: &Value,
) -> Result<()> {
    let (writes, running): (bool, bool) = sqlx::query_as(
        "WITH RECURSIVE descendants AS (
           SELECT id FROM checklist.attempts WHERE project_id=$1 AND parent_attempt_id=$2 AND state='active'
           UNION SELECT child.id FROM checklist.attempts child JOIN descendants ON child.parent_attempt_id=descendants.id
             WHERE child.project_id=$1 AND child.state='active'
         )
         SELECT EXISTS(SELECT 1 FROM descendants d JOIN checklist.reservations r ON r.project_id=$1 AND r.attempt_id=d.id
                  WHERE r.released_at IS NULL AND r.permission='write'),
                EXISTS(SELECT 1 FROM checklist.workflow_records w WHERE w.project_id=$1 AND w.family='source_execution'
                   AND (w.parent_id=$2 OR w.parent_id IN (SELECT id FROM descendants))
                   AND (w.state IN ('queued','running','interrupted') OR w.details->'process_stop_unverified'='true'::jsonb))",
    )
    .bind(project)
    .bind(&a.id)
    .fetch_one(&mut *db)
    .await?;
    if writes {
        return Err(Fault::code("CHILD_WRITERS_ACTIVE"));
    }
    if running {
        return Err(Fault::code("SOURCE_EXECUTION_ACTIVE"));
    }
    let ended: bool = sqlx::query_scalar(
        "WITH RECURSIVE descendants AS (
            SELECT id FROM checklist.attempts WHERE project_id=$1 AND parent_attempt_id=$2 AND state='active'
            UNION SELECT child.id FROM checklist.attempts child JOIN descendants ON child.parent_attempt_id=descendants.id
              WHERE child.project_id=$1 AND child.state='active'
          ), ended AS (
            UPDATE checklist.attempts SET state=CASE WHEN id=$2 THEN $4 ELSE 'parent_ended' END,
             revision=revision+1,ended_at=statement_timestamp(),token_verifier=NULL,token_epoch=token_epoch+1,
             details=CASE WHEN id=$2 THEN (details-'review_draft') || $5::jsonb ELSE details END
            WHERE project_id=$1 AND state='active' AND ((id=$2 AND revision=$3) OR id IN (SELECT id FROM descendants))
            RETURNING id,ended_at
          ), releases AS (
            UPDATE checklist.reservations r SET released_at=e.ended_at FROM ended e
             WHERE r.project_id=$1 AND r.attempt_id=e.id AND r.released_at IS NULL
          ) SELECT EXISTS(SELECT 1 FROM ended WHERE id=$2)",
    )
    .bind(project)
    .bind(&a.id)
    .bind(a.revision)
    .bind(state)
    .bind(details)
    .fetch_one(db)
    .await?;
    if !ended {
        return Err(Error::Conflict.into());
    }
    Ok(())
}

pub fn final_report(args: &Value, actor: &Actor) -> Result<Value> {
    let mut snapshot = json!({});
    if let Some(value) = args.get("final_report") {
        if actor.proof.is_some() {
            return Err(Fault::code("HUMAN_CHANNEL_REQUIRED"));
        }
        let report = crate::validation::text(value, 64_000).map_err(Fault::code)?;
        snapshot = json!({"final_report":report,"final_report_author":actor.principal,
            "final_report_origin":"agent",
            "final_report_sha256":checklist_domain::identity::Digest::hash(report.as_bytes())});
    }
    Ok(snapshot)
}

pub async fn independent(
    db: &mut PgConnection,
    p: &str,
    manifest: &str,
    actor: &Actor,
) -> Result<()> {
    let session = Some(actor.issuer.as_str());
    if contributor(db, p, Some(manifest), &actor.principal, session, &json!([])).await? {
        return Err(Fault::code("REVIEW_INDEPENDENCE"));
    }
    Ok(())
}

/// True when the reviewer shares a principal, a session or a native conversation
/// with a recorded implementation identity of `manifest` or of `recorded`.
/// The shared installation label of one issuer app is not an identity.
pub async fn contributor(
    db: &mut PgConnection,
    p: &str,
    manifest: Option<&str>,
    principal: &str,
    session: Option<&str>,
    recorded: &Value,
) -> Result<bool> {
    Ok(sqlx::query_scalar(include_str!("independence.sql"))
        .bind(p)
        .bind(manifest)
        .bind(principal)
        .bind(session)
        .bind(recorded)
        .fetch_one(db)
        .await?)
}
