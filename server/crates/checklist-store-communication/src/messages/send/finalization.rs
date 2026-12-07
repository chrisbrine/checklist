use super::*;
pub(super) async fn correction(
    db: &mut PgConnection,
    work: &mut Write<'_>,
    input: &Send,
    note: &mut Note<'_>,
) -> Result<(), Fault> {
    let project = work.project;
    let body = note.body;
    if let Some(correction) = input.correction_of.as_deref() {
        let original = lock_original(db, project, correction).await?;
        if original.author != work.actor.principal
            || original.author_kind != work.actor.kind
            || original.task.as_deref() != note.task
            || original.conversation != note.conversation
        {
            return Err(Fault::code("FORBIDDEN"));
        }
        note.details["correction_of"] = json!(correction);
        if note.kind == "retraction" && original.direction {
            save_disposition(
                db,
                work,
                &original,
                "waived",
                None,
                json!({"reason":body,"retracted":true}),
            )
            .await?;
        }
    }

    Ok(())
}
pub(super) fn permit_reply(
    work: &Write<'_>,
    input: &Send,
    explicit: Option<&str>,
    route: &routing::Route,
    note: &mut Note<'_>,
    bounded_reply: bool,
) {
    if input.expects_reply && !bounded_reply {
        let target = explicit
            .and_then(|s| route.targets.get(s))
            .or_else(|| {
                route
                    .targets
                    .values()
                    .find(|target| target.role == "handler")
            })
            .or_else(|| {
                route
                    .targets
                    .values()
                    .find(|target| target.role == "triage_orchestrator")
            });
        if let Some(target) = target {
            note.details["reply_allowed"] = json!(true);
            note.details["reply_used"] = json!(false);
            note.details["reply_recipient_session_id"] = json!(target.session);
            note.details["reply_recipient_authorization_generation"] =
                json!(target.generation.to_string());
            note.details["reply_recipient_grant"] = json!(target.grant);
            note.details["reply_sender_grant"] = json!(work.actor.grant);
            note.details["reply_sender_session_id"] =
                json!(work.actor.session.as_deref().unwrap_or("human"));
            note.details["reply_sender_authorization_generation"] = work
                .actor
                .generation
                .map_or_else(|| json!("human"), |g| json!(g.to_string()));
        }
    }
}
pub(super) async fn finish(
    db: &mut PgConnection,
    work: &mut Write<'_>,
    mut note: Note<'_>,
    route: routing::Route,
    reply: Option<&Original>,
    explicit: Option<&str>,
) -> Result<Value, Fault> {
    let notice =
        pickup_notice::prepare(db, work, explicit.and_then(|id| route.targets.get(id))).await?;
    if let Some(original) = reply {
        sqlx::query("UPDATE checklist.messages SET revision=revision+1,details=details || '{\"reply_used\":true}'
                 WHERE project_id=$1 AND id=$2")
        .bind(work.project).bind(&original.id).execute(&mut *db).await?;
        work.emit(
            &original.id,
            "message_reply_allowance_used",
            "message",
            original.revision + 1,
            json!({}),
        );
    }
    if note.task.is_some() {
        if let Some(triage) = note.triage.take() {
            note.details["triage_id"] = json!(triage);
        }
        if let Some(epic) = note.epic.take() {
            note.details["epic_id"] = json!(epic);
        }
    }
    let result = append(db, work, note, route).await?;
    let message = result["id"].as_str().ok_or(Error::Conflict)?;
    if result["delivery_status"] == "queued" {
        pickup_notice::save_sender_fence(db, work, message).await?;
    }
    if let Some(notice) = notice {
        notice.save(db, work, message).await?;
    }
    Ok(result)
}
