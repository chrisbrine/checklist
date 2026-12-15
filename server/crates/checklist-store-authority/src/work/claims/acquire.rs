use super::*;
pub(super) async fn resume_returned(
    db: &mut PgConnection,
    work: &mut Work<'_>,
    args: &Value,
    phase: &str,
    frozen: Option<&FrozenClaim<'_>>,
    live: Attempt,
) -> Result<Value> {
    if phase == "implementation"
        && live.phase == phase
        && live.parent.is_none()
        && live.state == "active"
        && live.same_store(work.generation)
        && !live.details["returned_from_review_id"].is_null()
        && work
            .binding
            .as_ref()
            .is_some_and(|binding| live.bound_to(binding))
        && args.get("file_scopes").is_none()
        && args.get("lane_scopes").is_none()
        && frozen.is_none()
    {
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
    let (recovery, next_step) = if self_held {
        (
            "work_recover",
            "Call work_recover with project_id, task_id, expected_revision, action=\"confirm_stopped_revoke\", observation_refs, file_state_refs, and reason.",
        )
    } else {
        (
            "work_takeover",
            "Call work_takeover with project_id, task_id, current expected_revision, and a reason.",
        )
    };
    Err(Fault::Rule(
        "CLAIM_CONFLICT",
        json!({
            "current_attempt_id": live.id,
            "holder_is_caller": self_held,
            "holder_session_id": live.session,
            "recovery_tool": recovery,
            "next_step": next_step,
        }),
    ))
}
fn direction_scope<'a>(work: &'a Work<'a>) -> crate::directions::DirectionScope<'a> {
    crate::directions::DirectionScope {
        project: work.project,
        task: work.task,
        actor: &work.actor,
        ticket: &work.ticket,
        settings: &work.settings,
    }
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
    if args.get("direction_cursor").is_some() {
        let scope = direction_scope(work);
        crate::directions::verify_supplied(direction_proof, db, &scope, args).await?;
    }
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
        let scope = direction_scope(work);
        reply["direction_cursor"] = json!(crate::directions::mint(proof, db, &scope).await?);
    }
    Ok(reply)
}
