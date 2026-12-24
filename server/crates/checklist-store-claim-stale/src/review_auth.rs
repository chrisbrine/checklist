//! Cause-differentiated `STALE_CLAIM` verification helpers shared by review and submit routes (CL-839).

use crate::{
    ReviewAttemptRef,
    review_claim::{Attempt, Binding, Claim, load, lookup},
    stale_no_active_attempt, stale_review_attempt, stale_session_generation,
};
use checklist_store_projects::{Actor, Fault};
use serde_json::Value;
use sqlx::PgConnection;

type Result<T> = std::result::Result<T, Fault>;

/// Verify the caller's live broker session binding against a specific ticket,
/// returning a cause-differentiated `STALE_CLAIM` on generation mismatch.
pub async fn verify_binding_for(
    db: &mut PgConnection,
    (project, task): (&str, &str),
    ticket: &Value,
    actor: &Actor,
    lock: bool,
) -> Result<Binding> {
    let live = lookup(db, project, &actor.issuer, lock)
        .await?
        .ok_or_else(|| Fault::code("UNVERIFIED_SESSION"))?;
    if live.principal != actor.principal || live.generation != actor.generation {
        return Err(stale_session_generation(ticket, task, &actor.issuer));
    }
    Ok(live)
}

/// Diagnose why a review/submit attempt failed verification.
async fn stale_attempt_fault(
    db: &mut PgConnection,
    claim: &Claim<'_>,
    attempt: &Attempt,
    live: Option<&Binding>,
    is_live_top: bool,
) -> Result<Fault> {
    let info = ReviewAttemptRef {
        id: &attempt.id,
        state: &attempt.state,
        session: attempt.session.as_deref(),
        principal: attempt.principal.as_deref(),
        same_store: attempt.same_store(),
    };
    stale_review_attempt(
        db,
        (claim.ticket, claim.task),
        claim.actor,
        &info,
        (
            live.is_some(),
            live.is_some_and(|b| attempt.bound_to(b)),
            is_live_top,
        ),
    )
    .await
}

/// Load and verify ownership of the live top-level attempt for read-only prepare routes.
pub async fn load_owned_top(
    db: &mut PgConnection,
    (project, phase, allow_revoked): (&str, &str, bool),
    claim: &Claim<'_>,
    explicit_attempt: Option<&str>,
    live: Option<&Binding>,
) -> Result<Attempt> {
    let Some(target) = explicit_attempt.or(claim.current_attempt) else {
        return Err(stale_no_active_attempt(
            claim.ticket,
            claim.task,
            explicit_attempt,
        ));
    };
    let attempt = match load(db, project, target).await {
        Ok(attempt) => attempt,
        Err(Fault::Rule("NOT_FOUND", _)) => {
            return Err(stale_no_active_attempt(
                claim.ticket,
                claim.task,
                Some(target),
            ));
        }
        Err(err) => return Err(err),
    };
    check_live_top(db, claim, &attempt, live, (phase, allow_revoked)).await?;
    if !attempt.owned_by(claim.actor, live) {
        return Err(stale_attempt_fault(db, claim, &attempt, live, true).await?);
    }
    Ok(attempt)
}

/// Verify `Attempt::live_top` and upgrade bare `STALE_CLAIM` to a structured diagnosis.
pub async fn check_live_top(
    db: &mut PgConnection,
    claim: &Claim<'_>,
    attempt: &Attempt,
    live: Option<&Binding>,
    (phase, allow_revoked): (&str, bool),
) -> Result<()> {
    match attempt.live_top(claim, phase) {
        Ok(()) => Ok(()),
        Err(Fault::Rule("POLICY_DENIED", _)) if allow_revoked => Ok(()),
        Err(Fault::Rule("STALE_CLAIM", _)) => {
            Err(stale_attempt_fault(db, claim, attempt, live, false).await?)
        }
        Err(err) => Err(err),
    }
}

/// Return `CLAIM_RECOVERY_REQUIRED` for the active same-session holder, or a structured
/// `STALE_CLAIM` fault for another holder / new session of the same conversation.
pub async fn auth_failure(
    db: &mut PgConnection,
    claim: &Claim<'_>,
    attempt: &Attempt,
    live: Option<&Binding>,
) -> Fault {
    if claim.actor.proof.is_none()
        && attempt.session.as_deref() == Some(&claim.actor.issuer)
        && attempt.principal.as_deref() == Some(&claim.actor.principal)
    {
        return Fault::claim_recovery_required(&attempt.id);
    }
    match stale_attempt_fault(db, claim, attempt, live, true).await {
        Ok(fault) | Err(fault) => fault,
    }
}
