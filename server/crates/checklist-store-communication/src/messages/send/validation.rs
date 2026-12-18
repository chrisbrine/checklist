use super::*;
pub(super) fn flags(input: &Send, work: &Write<'_>, explicit: Option<&str>) -> Result<bool, Fault> {
    let protected = input.requires_action || input.correction_of.is_some();
    if (explicit.is_some() && (input.audience.is_some() || protected))
        || (protected && input.audience.is_some_and(|a| a != Audience::All))
        || (input.triage_id.is_some() && input.epic_id.is_some())
        || (input.expected_recipient_generation.is_some()
            && (explicit.is_none() || work.actor.proof.is_none()))
    {
        return Err(Fault::code("INVALID_INPUT"));
    }

    Ok(protected)
}
pub(super) fn note<'a>(input: &'a Send, body: &'a str) -> Result<Note<'a>, Fault> {
    let note = Note {
        body,
        task: input.task_id.as_deref(),
        triage: input.triage_id.as_deref(),
        epic: input.epic_id.as_deref(),
        kind: input
            .kind
            .as_deref()
            .unwrap_or(if input.correction_of.is_some() {
                "correction"
            } else {
                "note"
            }),
        audience: input.audience,
        direction: input.requires_action,
        reply_to: input.reply_to.as_deref(),
        conversation: None,
        details: json!({}),
        content_source: None,
    };
    if !matches!(
        note.kind,
        "note" | "question" | "handoff" | "finding" | "correction" | "retraction"
    ) || (matches!(note.kind, "correction" | "retraction") != input.correction_of.is_some())
    {
        return Err(Fault::code("INVALID_INPUT"));
    }
    Ok(note)
}
pub(super) async fn destination(
    db: &mut PgConnection,
    work: &Write<'_>,
    input: &Send,
    explicit: Option<&str>,
) -> Result<(), Fault> {
    let project = work.project;
    if let Some(expected) = input.expected_destination.as_deref() {
        if work.actor.proof.is_none()
            || explicit.is_some()
            || input.epic_id.is_some()
            || input.task_id.is_some() == input.triage_id.is_some()
        {
            return Err(Fault::code("INVALID_INPUT"));
        }
        let subject = input
            .task_id
            .as_ref()
            .or(input.triage_id.as_ref())
            .expect("one subject");
        let current = crate::destination::owner_note_destination(
            db,
            project,
            subject,
            input.task_id.is_some(),
        )
        .await?;
        if current["writable"] != true || current["token"] != expected {
            return Err(Fault::code("RECIPIENT_CHANGED"));
        }
    }
    Ok(())
}
pub(super) fn attach_reply<'a>(
    note: &mut Note<'a>,
    reply: Option<&'a Original>,
    bounded_reply: bool,
    reply_action: bool,
) -> Result<(), Fault> {
    if let Some(original) = reply {
        if reply_action && note.task.is_none() {
            note.task = original.task.as_deref();
        }
        if original.task.as_deref() != note.task
            || matches!((original.triage.as_deref(), note.triage), (Some(old), Some(new)) if old != new)
        {
            return Err(Fault::code("INVALID_INPUT"));
        }
        note.triage = note.triage.or(original.triage.as_deref());
        note.epic = note.epic.or(original.epic.as_deref());
        if note.triage.is_some() && note.epic.is_some() {
            return Err(Fault::code("INVALID_INPUT"));
        }
        if bounded_reply {
            note.conversation.clone_from(&original.conversation);
        }
    }
    Ok(())
}
pub(super) async fn scope(
    db: &mut PgConnection,
    work: &Write<'_>,
    input: &Send,
    note: &Note<'_>,
    explicit: Option<&str>,
    flags: Routing<'_>,
) -> Result<(), Fault> {
    check_mention_policy(input, note, explicit, flags)?;
    let composer = work.actor.proof.is_some()
        && explicit.is_some()
        && input.expected_recipient_generation.is_some();
    check_task(db, work, input, note, composer).await?;
    check_groups(db, work.project, note).await
}

fn check_mention_policy(
    input: &Send,
    note: &Note<'_>,
    explicit: Option<&str>,
    flags: Routing<'_>,
) -> Result<(), Fault> {
    let plain_send = !flags.protected && !flags.bounded_reply && !flags.tracked_reply;
    if input.mention_target.is_some() && !(plain_send && input.epic_id.is_none()) {
        return Err(Fault::code("INVALID_INPUT"));
    }
    let ordinary = plain_send && explicit.is_none() && note.task.is_some();
    if ordinary && input.mention_target.is_none() {
        mentions::require_unmentioned(note.body)?;
    }
    Ok(())
}
async fn check_task(
    db: &mut PgConnection,
    work: &Write<'_>,
    input: &Send,
    note: &Note<'_>,
    composer: bool,
) -> Result<(), Fault> {
    let project = work.project;
    if let Some(task) = note.task {
        let ticket = ticket(db, project, task).await?;
        if input.mention_target.is_some() && ticket["trashed"] == true {
            return Err(Fault::code("RECIPIENT_CHANGED"));
        }
        let attempt = ticket["active_attempt_id"].as_str().unwrap_or("");
        if input
            .expected_attempt_id
            .as_deref()
            .is_some_and(|expected| expected != attempt)
        {
            return Err(Fault::code("RECIPIENT_CHANGED"));
        }
        if composer
            && (ticket["trashed"] == true
                || ticket["archived"] == true
                || ticket["category"]
                    .as_str()
                    .is_some_and(reads::closed_status))
        {
            return Err(Fault::code("INVALID_TRANSITION"));
        }
    } else if note.direction || input.correction_of.is_some() || input.expected_attempt_id.is_some()
    {
        return Err(Fault::code("INVALID_INPUT"));
    }
    Ok(())
}
async fn check_groups(db: &mut PgConnection, project: &str, note: &Note<'_>) -> Result<(), Fault> {
    if let Some(triage) = note.triage {
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM checklist.triages WHERE project_id=$1 AND id=$2)",
        )
        .bind(project)
        .bind(triage)
        .fetch_one(&mut *db)
        .await?;
        if !exists {
            return Err(Fault::code("NOT_FOUND"));
        }
    }
    if let Some(epic) = note.epic {
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM checklist.epics WHERE project_id=$1 AND id=$2)",
        )
        .bind(project)
        .bind(epic)
        .fetch_one(&mut *db)
        .await?;
        if !exists {
            return Err(Fault::code("NOT_FOUND"));
        }
    }
    Ok(())
}
