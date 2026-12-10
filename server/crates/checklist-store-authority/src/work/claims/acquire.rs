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
pub(super) async fn review_attempt(
    db: &mut PgConnection,
    work: &Work<'_>,
    args: &Value,
    attempt: &mut Attempt,
) -> Result<()> {
    attempt.request = Some(id(&args["review_request_id"])?.into());
    attempt.manifest = Some(id(&args["target_manifest_id"])?.into());
    attempt.gate = Some(required_text(args, "gate", 100)?.into());
    review_target(db, work, attempt, "queued").await?;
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
    token: String,
    phase: &str,
) -> Result<Value> {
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
    Ok(claim_view(work, attempt, scopes, token))
}
