use super::*;
pub(super) async fn resume_returned(
    db: &mut PgConnection,
    work: &mut Work<'_>,
    args: &Value,
    phase: &str,
    frozen: Option<&FrozenClaim<'_>>,
    live: Attempt,
) -> Result<Value> {
    let bound = work.binding.as_ref().is_some_and(|b| live.bound_to(b));
    if checklist_store_claim_stale::can_resume_returned(
        (phase, &live.phase, &live.state),
        (
            live.parent.is_some(),
            live.same_store(work.generation),
            bound,
            frozen.is_some(),
        ),
        (&live.details, args),
    ) {
        live.policy_current()?;
        let token = attempts::rotate(db, work.project, &live).await?;
        let scopes = attempts::scopes(db, work.project, &live.id, false).await?;
        work.reconcile(db, WorkEvent::Claim { review: false })
            .await?;
        return Ok(claim_view(work, &live, &scopes, token));
    }
    let self_held = work.binding.as_ref().is_some_and(|b| b.holds(&live));
    if self_held && live.same_store(work.generation) && frozen.is_none() {
        return Err(Fault::claim_recovery_required(&live.id));
    }
    Err(checklist_store_claim_stale::claim_conflict_fault(
        &live.id,
        live.session.as_deref(),
        self_held,
    ))
}

pub(super) async fn review_attempt(
    db: &mut PgConnection,
    work: &Work<'_>,
    args: &Value,
    attempt: &mut Attempt,
    direction_proof: Option<&crate::directions::DirectionProof<'_>>,
) -> Result<()> {
    attempt.request = Some(id(&args["review_request_id"])?.into());
    attempt.manifest = Some(id(&args["target_manifest_id"])?.into());
    attempt.gate = Some(required_text(args, "gate", 100)?.into());
    review_target(db, work, attempt, "queued").await?;
    let scope = work.direction_scope();
    crate::directions::verify_supplied(direction_proof, db, &scope, args).await?;
    let (revision, snapshot): (Option<i64>, Option<Value>) = sqlx::query_as(
            "SELECT m.policy_revision::bigint,COALESCE(m.details->'policy_snapshot',a.details->'policy_snapshot')
             FROM checklist.manifests m LEFT JOIN checklist.attempts a ON a.project_id=m.project_id AND a.id=m.attempt_id
             WHERE m.project_id=$1 AND m.id=$2",
        ).bind(work.project).bind(&attempt.manifest).fetch_one(&mut *db).await?;
    attempt.policy_revision = revision.or(attempt.policy_revision);
    if let Some(snapshot) = snapshot {
        attempt.details["policy_snapshot"] = snapshot;
    }

    Ok(())
}

pub(super) async fn publish(
    db: &mut PgConnection,
    work: &mut Work<'_>,
    attempt: &Attempt,
    scopes: &Scopes,
    args: &Value,
    direction_proof: Option<&crate::directions::DirectionProof<'_>>,
) -> Result<Value> {
    if let Some(request) = attempt.request.as_deref() {
        change_request(db, work.project, request, "queued", "active").await?;
    }
    let token = attempts::insert(db, work.project, attempt).await?;
    reservations::replace(db, work, attempt, scopes).await?;
    let phase = attempt.phase.as_str();
    let status = if phase == "review" {
        "review"
    } else {
        "active"
    };
    let rev = work
        .point_ticket(db, None, Some(&attempt.id), Some(status))
        .await?;
    work.reconcile(
        db,
        WorkEvent::Claim {
            review: phase == "review",
        },
    )
    .await?;
    work.event(
        "work_claimed",
        rev,
        json!({"attempt_id":attempt.id,"phase":phase}),
    );
    let mut reply = claim_view(work, attempt, scopes, token);
    if phase == "review"
        && args.get("direction_cursor").is_some()
        && let Some(proof) = direction_proof
    {
        let scope = work.direction_scope();
        reply["direction_cursor"] = json!(crate::directions::mint(proof, db, &scope).await?);
    }
    Ok(reply)
}
