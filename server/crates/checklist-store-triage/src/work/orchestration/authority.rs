use super::*;

pub(super) async fn reconcile(
    db: &mut PgConnection,
    actor: &Actor,
    previous: Current,
    events: Vec<EventDraft>,
    change: &SessionAuthorityChange,
) -> Result<Vec<EventDraft>, Error> {
    let mut write = TriageWrite {
        project: &previous.project,
        actor,
        events,
    };
    let (reason, generation) = match *change {
        SessionAuthorityChange::IssuerRevoked => ("issuer_revoked", None),
        SessionAuthorityChange::Reenrolled {
            prior_generation,
            new_generation,
            preserve_binding,
        } => (
            "agent_reenrolled",
            (preserve_binding && previous.generation == prior_generation).then_some(new_generation),
        ),
    };
    let (kind, ended) = if let Some(generation) = generation {
        let changed = sqlx::query(
                "UPDATE checklist.triage_orchestrations SET revision=revision+1,authorization_generation=$4
                 WHERE project_id=$1 AND id=$2 AND revision=$3 AND ended_at IS NULL",
            ).bind(&previous.project).bind(&previous.id).bind(previous.revision).bind(generation)
             .execute(&mut *db).await?.rows_affected();
        if changed != 1 {
            return Err(Error::Conflict);
        }
        ("triage_orchestration_recovery_required", None)
    } else {
        write
            .update_orchestration(db, &previous, "fenced", json!({}))
            .await?;
        ("triage_orchestration_fenced", Some(reason))
    };
    write
        .record_orchestration_change(
            db,
            &previous.triage,
            kind,
            json!({
                "orchestration_id":previous.id,"reason":reason,
                "member_claims_unchanged":true,"memberships_unchanged":true
            }),
            ended,
        )
        .await?;
    Ok(write.events)
}
