use super::*;
pub(super) async fn previous(
    db: &mut PgConnection,
    w: &Work<'_>,
    id: &str,
    a: &Value,
    target: &Binding,
) -> Result<Attempt> {
    let old = attempts::load(db, w.project, id).await?;
    let stale = old.state != "active" || old.task != w.task || old.parent.is_some();
    if stale || !old.same_store(w.generation) {
        return Err(claims::stale_for_attempt(db, w, &old).await?);
    }
    if old.session.as_deref() == Some(&target.session) {
        if !target.holds(&old) {
            return Err(Fault::code("FORBIDDEN"));
        }
        if old.details["policy_authority_revoked"] == true {
            return Err(Fault::code("POLICY_DENIED"));
        }
    }
    claims::validate_selection(w, a, &old.phase)?;
    claims::review_target(db, w, &old, "active").await?;
    Ok(old)
}
pub(super) async fn scopes(
    db: &mut PgConnection,
    w: &Work<'_>,
    old: &Attempt,
    a: &Value,
    pf: Option<&VerifiedFiles>,
    t: &Binding,
) -> Result<Scopes> {
    if t.holds(old) {
        let mut inherited = attempts::scopes(db, w.project, &old.id, false).await?;
        inherited_files(t, old, &mut inherited, pf)?;
        if scope_input(a, pf, inherited.clone())? != inherited {
            return Err(Fault::code("SCOPE_CONFLICT"));
        }
        return Ok(inherited);
    }
    if a.get("file_scopes").is_some() || a.get("lane_scopes").is_some() {
        return scope_input(a, pf, Scopes::default());
    }
    let mut scopes = attempts::scopes(db, w.project, &old.id, false).await?;
    inherited_files(t, old, &mut scopes, pf)?;
    Ok(scopes)
}
pub(super) fn attempt(w: &Work<'_>, old: &Attempt, reason: &str) -> Attempt {
    let pol = if old.phase == "review" {
        &old.details["policy_snapshot"]
    } else {
        &w.settings["policy"]
    };
    let d = json!({"policy_snapshot":pol,"takeover_from_attempt_id":old.id,"takeover_reason":reason,"takeover_context":old.details["progress"]});
    let mut next = attempts::fresh(w, &old.phase, None, d);
    (next.request, next.manifest, next.gate) =
        (old.request.clone(), old.manifest.clone(), old.gate.clone());
    if next.phase == "review" {
        next.policy_revision = old.policy_revision;
        if let Some(req) = old
            .details
            .get("review_requirement_snapshot")
            .filter(|v| !v.is_null())
        {
            next.details["review_requirement_snapshot"] = req.clone();
        }
    }
    if old.session == next.session && !old.details["pending_policy_revision"].is_null() {
        next.policy_revision = old.policy_revision;
        for k in [
            "policy_snapshot",
            "pending_policy_revision",
            "pending_policy_snapshot",
        ] {
            next.details[k] = old.details[k].clone();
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
pub(super) fn bodies(
    (l, p, r): (&str, &str, &str),
    same: bool,
    disp: bool,
) -> (String, Option<String>, bool) {
    let f = |h, t| format!("{l} {h} {p} claim{t}. Reason: {r}");
    const STOP: &str =
        "Your claim ended. Stop changing its files and leave useful context on the ticket.";
    if !disp {
        let (h, t) = if same {
            ("recovered its own", " (same holder session; new attempt)")
        } else {
            (
                "took over this ticket's",
                " (reassigned to a new holder session)",
            )
        };
        return (f(h, t), None, same);
    }
    let (h, bt, oh, ot) = if same {
        (
            "recovered this ticket's",
            ", ending delegated child claims",
            "recovered its own",
            " (same holder session; displaced child holders were notified separately)",
        )
    } else {
        (
            "took over this ticket's",
            "",
            "took over this ticket's",
            " (reassigned to a new holder session; prior holder was notified separately)",
        )
    };
    (format!("{}\n{STOP}", f(h, bt)), Some(f(oh, ot)), false)
}
pub(super) async fn publish(
    db: &mut PgConnection,
    w: &mut Work<'_>,
    old: &Attempt,
    next: &Attempt,
    sc: &Scopes,
    rep: Replacement<'_>,
) -> Result<Value> {
    let Replacement {
        prior,
        details,
        reason,
    } = rep;
    for a in prior {
        attempts::finish(db, w.project, a, "taken_over", details).await?;
    }
    reservations::validate(db, w, next, sc, &BTreeSet::new()).await?;
    let token = attempts::insert(db, w.project, next).await?;
    reservations::replace(db, w, next, sc).await?;
    let rev = w
        .point_ticket(db, Some(&old.id), Some(&next.id), None)
        .await?;
    let (review, same) = (next.phase == "review", old.session == next.session);
    let event = if same {
        WorkEvent::ClaimRecovery { review }
    } else {
        set_agent_preference(db, w, "takeover", &json!(reason), &next.id).await?;
        WorkEvent::Claim { review }
    };
    w.reconcile(db, event).await?;
    let ev = json!({"attempt_id":next.id,"from_attempt_id":old.id,"from_session_id":old.session,"phase":old.phase,"reason":reason});
    w.event("work_taken_over", rev, ev);
    let label = w.actor.display(db, w.project).await?;
    let mut value = claims::claim_view(w, next, sc, token);
    value["transfer_kind"] = json!("takeover");
    let rec = holders(w, prior);
    let m = bodies((&label, &old.phase, reason), same, !rec.is_empty());
    value[TRANSFER_NOTICE_KEY] = transfer_notice(w, TransferKind::Takeover, rec, m)?;
    Ok(value)
}
