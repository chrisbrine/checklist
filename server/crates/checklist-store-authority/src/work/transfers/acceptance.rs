use super::*;
pub(super) fn validate_target(
    offer: &Offer,
    target: &Binding,
    method: &str,
    args: &Value,
) -> Result<()> {
    if offer.state != "offered"
        || target.session != offer.target
        || target.generation != offer.generation
        || target.domain != offer.domain
        || offer.details["target_workspace_id"] != target.workspace
        || offer.details["target_workspace_revision"] != target.workspace_revision
        || offer.details["target_installation"] != target.installation
    {
        return Err(Fault::code("STALE_CLAIM"));
    }

    if method == "work_handoff_accept" && args.get("expected_revision").is_some() {
        checklist_store_projects::revision(args, offer.revision)?;
    }
    Ok(())
}
pub(super) async fn scopes(
    db: &mut PgConnection,
    work: &Work<'_>,
    source: &Attempt,
    offer: &Offer,
    ancestors: &[Attempt],
    child: bool,
) -> Result<Scopes> {
    let scopes: Scopes = if child {
        require_child_capacity(db, work, source, ancestors).await?;
        let stored = match offer.payload_id {
            Some(payload) => checklist_store_admission::read_receipt_payload(db, payload).await?,
            None => offer.details["scopes"].clone(),
        };
        let scopes: Scopes = serde_json::from_value(stored).map_err(|_| Error::Conflict)?;
        let bound = attempts::scopes(db, work.project, &source.id, false).await?;
        if !bound.encloses(&scopes) {
            return Err(Fault::code("SCOPE_CONFLICT"));
        }
        scopes
    } else {
        attempts::require_no_writable_children(db, work.project, source).await?;
        attempts::require_no_source(db, work.project, source).await?;
        attempts::scopes(db, work.project, &source.id, false).await?
    };

    Ok(scopes)
}
pub(super) fn attempt(work: &Work<'_>, source: &Attempt, offer: &Offer, child: bool) -> Attempt {
    let parent = if child {
        Some(source.id.clone())
    } else {
        source.parent.clone()
    };
    let mut details = json!({"policy_snapshot":source.details["policy_snapshot"]});
    if child {
        if let Some(brief) = offer.details.get("brief") {
            details["brief"] = brief.clone();
        }
    } else {
        details["handoff_from_attempt_id"] = json!(source.id);
        details["handoff_context"] = offer.details["summary"].clone();
    }
    let mut attempt = attempts::fresh(work, "implementation", parent, details);
    attempt.policy_revision = source.policy_revision;

    attempt
}
pub(super) async fn release_source(
    db: &mut PgConnection,
    work: &Work<'_>,
    source: &Attempt,
    attempt: &Attempt,
    ancestors: Vec<Attempt>,
    child: bool,
) -> Result<BTreeSet<String>> {
    let mut exempt: BTreeSet<_> = ancestors.into_iter().map(|a| a.id).collect();
    if child {
        // The parent can share files with the child. Active siblings still use lane capacity.
        exempt.insert(source.id.clone());
    } else {
        // Release the source's reservations before checking the replacement in the same savepoint.
        attempts::finish(
            db,
            work.project,
            source,
            "handed_off",
            &json!({"accepted_attempt_id":attempt.id}),
        )
        .await?;
    }

    Ok(exempt)
}
pub(super) async fn publish(
    db: &mut PgConnection,
    work: &mut Work<'_>,
    source: &Attempt,
    attempt: &Attempt,
    offer: &Offer,
    child: bool,
) -> Result<()> {
    if child {
        sqlx::query(
            "UPDATE checklist.workflow_records SET state='accepted',revision=revision+1,
             details=details || jsonb_build_object('accepted_attempt_id',$3::text) WHERE project_id=$1 AND id=$2",
        ).bind(work.project).bind(&offer.id).bind(&attempt.id).execute(&mut *db).await?;
    } else {
        sqlx::query(
            "UPDATE checklist.handoffs SET state='accepted',revision=revision+1,accepted_attempt_id=$3 WHERE project_id=$1 AND id=$2",
        ).bind(work.project).bind(&offer.id).bind(&attempt.id).execute(&mut *db).await?;
        if attempt.parent.is_none() {
            work.point_ticket(db, Some(&source.id), Some(&attempt.id), None)
                .await?;
            set_agent_preference(
                db,
                work,
                "accepted_handoff",
                &offer.details["summary"],
                &offer.id,
            )
            .await?;
            work.reconcile(db, WorkEvent::Claim { review: false })
                .await?;
        }
    }

    Ok(())
}
