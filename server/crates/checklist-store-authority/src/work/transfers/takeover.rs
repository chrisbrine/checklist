use super::*;
pub(super) async fn previous(
    db: &mut PgConnection,
    work: &Work<'_>,
    id: &str,
    args: &Value,
    target: &Binding,
) -> Result<Attempt> {
    let old = attempts::load(db, work.project, id).await?;
    if old.state != "active"
        || old.task != work.task
        || old.parent.is_some()
        || !old.same_store(work.generation)
    {
        return Err(claims::stale_for_attempt(db, work, &old).await?);
    }
    if old.session.as_deref() == Some(&target.session) {
        if !target.holds(&old) {
            return Err(Fault::code("FORBIDDEN"));
        }
        if old.details["policy_authority_revoked"] == true {
            return Err(Fault::code("POLICY_DENIED"));
        }
    }
    claims::validate_selection(work, args, &old.phase)?;
    claims::review_target(db, work, &old, "active").await?;

    Ok(old)
}
pub(super) async fn scopes(
    db: &mut PgConnection,
    work: &Work<'_>,
    old: &Attempt,
    args: &Value,
    proof: Option<&VerifiedFiles>,
    target: &Binding,
) -> Result<Scopes> {
    if target.holds(old) {
        let mut inherited = attempts::scopes(db, work.project, &old.id, false).await?;
        inherited_files(target, old, &mut inherited, proof)?;
        let selected = scope_input(args, proof, inherited.clone())?;
        if selected != inherited {
            return Err(Fault::code("SCOPE_CONFLICT"));
        }
        return Ok(inherited);
    }
    let scopes = if args.get("file_scopes").is_some() || args.get("lane_scopes").is_some() {
        scope_input(args, proof, Scopes::default())?
    } else {
        let mut scopes = attempts::scopes(db, work.project, &old.id, false).await?;
        inherited_files(target, old, &mut scopes, proof)?;
        scopes
    };

    Ok(scopes)
}
pub(super) fn attempt(work: &Work<'_>, old: &Attempt, reason: &str) -> Attempt {
    let mut next = attempts::fresh(
        work,
        &old.phase,
        None,
        json!({
            "policy_snapshot":if old.phase == "review" { &old.details["policy_snapshot"] } else { &work.settings["policy"] },
            "takeover_from_attempt_id":old.id,"takeover_reason":reason,"takeover_context":old.details["progress"]
        }),
    );
    next.request = old.request.clone();
    next.manifest = old.manifest.clone();
    next.gate = old.gate.clone();
    if next.phase == "review" {
        next.policy_revision = old.policy_revision;
        if let Some(requirements) = old
            .details
            .get("review_requirement_snapshot")
            .filter(|value| !value.is_null())
        {
            next.details["review_requirement_snapshot"] = requirements.clone();
        }
    }
    if old.session == next.session && !old.details["pending_policy_revision"].is_null() {
        next.policy_revision = old.policy_revision;
        for key in [
            "policy_snapshot",
            "pending_policy_revision",
            "pending_policy_snapshot",
        ] {
            next.details[key] = old.details[key].clone();
        }
        next.details["pending_policy_checkpoint_revision"] = json!(next.revision);
    }

    next
}
pub(super) struct Replacement<'a> {
    pub prior: &'a [Attempt],
    pub details: &'a Value,
    pub reason: &'a str,
}
pub(super) async fn publish(
    db: &mut PgConnection,
    work: &mut Work<'_>,
    old: &Attempt,
    next: &Attempt,
    scopes: &Scopes,
    replacement: Replacement<'_>,
) -> Result<Value> {
    let Replacement {
        prior,
        details,
        reason,
    } = replacement;
    for a in prior {
        attempts::finish(db, work.project, a, "taken_over", details).await?;
    }
    reservations::validate(db, work, next, scopes, &BTreeSet::new()).await?;
    let token = attempts::insert(db, work.project, next).await?;
    reservations::replace(db, work, next, scopes).await?;
    let rev = work
        .point_ticket(db, Some(&old.id), Some(&next.id), None)
        .await?;
    let review = next.phase == "review";
    let event = if old.session == next.session {
        WorkEvent::ClaimRecovery { review }
    } else {
        set_agent_preference(db, work, "takeover", &json!(reason), &next.id).await?;
        WorkEvent::Claim { review }
    };
    work.reconcile(db, event).await?;
    work.event(
        "work_taken_over",
        rev,
        json!({"attempt_id":next.id,"from_attempt_id":old.id,
        "from_session_id":old.session,"phase":old.phase,"reason":reason}),
    );
    let label = work.actor.display(db, work.project).await?;
    let body = format!(
        "{label} took over this ticket's {} claim. Reason: {reason}\nYour claim ended. Stop changing its files and leave useful context on the ticket.",
        old.phase
    );
    let mut value = claims::claim_view(work, next, scopes, token);
    value["transfer_kind"] = json!("takeover");
    let recipients = holders(work, prior);
    value[TRANSFER_NOTICE_KEY] = notice(work, TransferKind::Takeover, recipients, body)?;
    Ok(value)
}
