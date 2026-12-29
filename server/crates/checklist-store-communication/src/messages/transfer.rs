use super::persist::{Note, append};
use super::*;
use checklist_domain::communication::{TRANSFER_NOTICE_KEY, TransferNotice};

/// Deliver the takeover or handoff notice that a work authority command
/// recorded in its reply. The notice goes to its explicit recipients and to
/// the Triage orchestrator through the protected writer, never to the author.
/// The command's changes are already written, so a rule refusal here fails
/// the whole transaction instead of committing as a refusal.
pub async fn deliver_transfer_notice(
    db: &mut PgConnection,
    mut work: TransactionWork<Value>,
) -> Result<TransactionWork<Value>, checklist_store_projects::ReadError> {
    match deliver(db, &mut work).await {
        Ok(()) => Ok(work),
        Err(Fault::Rule(..)) => Err(Error::Conflict.into()),
        Err(Fault::Store(error)) => Err(error.into()),
    }
}

async fn deliver(db: &mut PgConnection, work: &mut TransactionWork<Value>) -> Result<(), Fault> {
    let Some(raw) = work
        .outcome
        .as_object_mut()
        .and_then(|reply| reply.remove(TRANSFER_NOTICE_KEY))
    else {
        return Ok(());
    };
    let notice: TransferNotice =
        serde_json::from_value(raw).map_err(|_| Fault::Store(Error::InvalidInput))?;
    let route = route(db, &notice).await?;
    let mut write = Write {
        project: &notice.project_id,
        actor: Actor {
            principal: notice.author.clone(),
            session: Some(notice.author_session_id.clone()),
            generation: Some(notice.author_generation),
            proof: None,
            grant: None,
            kind: "worker",
        },
        events: Vec::new(),
    };
    let details = json!({"work_role_change":true,"protected_notice":notice.kind.notice().wire()});
    let message = append(
        db,
        &mut write,
        Note {
            body: &notice.body,
            task: Some(&notice.task_id),
            triage: None,
            epic: None,
            kind: "note",
            audience: None,
            direction: false,
            reply_to: None,
            conversation: None,
            details,
            content_source: None,
        },
        route,
    )
    .await?;
    work.outcome[notice.kind.reply_key()] = json!([{"message_id":message["id"],
        "delivery_status":message["delivery_status"],"deliveries":message["deliveries"]}]);
    work.events.extend(write.events);
    Ok(())
}

async fn route(db: &mut PgConnection, notice: &TransferNotice) -> Result<routing::Route, Fault> {
    let project = notice.project_id.as_str();
    let author = notice.author_session_id.as_str();
    let mut route = routing::transfer_orchestrator(db, project, &notice.task_id, author).await?;
    for recipient in &notice.recipients {
        if recipient.session_id == author {
            continue;
        }
        let Some(live) = routing::recipient(db, project, &recipient.session_id)
            .await?
            .filter(|live| live.generation == recipient.generation)
        else {
            continue;
        };
        if route
            .stale
            .as_ref()
            .is_some_and(|stale| stale["recipient_session_id"] == recipient.session_id)
        {
            route.stale = None;
        }
        let target = live.target(notice.kind.recipient_role(), recipient.attempt_id.clone());
        route.targets.insert(recipient.session_id.clone(), target);
    }
    Ok(route)
}
