use super::{send::ticket, *};

pub(super) struct Note<'a> {
    pub(super) body: &'a str,
    pub(super) task: Option<&'a str>,
    pub(super) triage: Option<&'a str>,
    pub(super) epic: Option<&'a str>,
    pub(super) kind: &'a str,
    pub(super) audience: Option<Audience>,
    pub(super) direction: bool,
    pub(super) reply_to: Option<&'a str>,
    pub(super) conversation: Option<String>,
    pub(super) details: Value,
    pub(super) content_source: Option<String>,
}

impl<'a> Note<'a> {
    fn task_note(task: &'a str, body: &'a str, details: Value) -> Self {
        Self {
            body,
            task: Some(task),
            triage: None,
            epic: None,
            kind: "note",
            audience: None,
            direction: false,
            reply_to: None,
            conversation: None,
            details,
            content_source: None,
        }
    }
}

pub struct ProtectedMessage<'a> {
    pub project: &'a str,
    pub task: &'a str,
    pub body: &'a str,
    pub kind: ProtectedNotice,
}

/// For committed verdict, takeover, handoff and health transitions. A
/// Human Request answer enters only through the verified response command.
pub async fn append_protected(
    db: &mut PgConnection,
    input: ProtectedMessage<'_>,
) -> Result<TransactionWork<Value>, checklist_store_projects::ReadError> {
    if input.kind == ProtectedNotice::HumanAnswer {
        return Err(Error::Unauthorized.into());
    }
    checklist_store_core::lock_project_work(db, input.project).await?;
    ticket(db, input.project, input.task).await?;
    let mut write = Write {
        project: input.project,
        actor: Actor::system(),
        events: Vec::new(),
    };
    let value = protected_note(
        db,
        &mut write,
        ProtectedNote {
            task: input.task,
            body: input.body,
            kind: input.kind,
            details: json!({}),
            requester: None,
        },
    )
    .await?;
    Ok(write.done(value))
}

pub async fn append_verdict(
    db: &mut PgConnection,
    input: ProtectedMessage<'_>,
    actor: &checklist_store_projects::Actor,
    details: Value,
    requires_pickup: bool,
) -> Result<Option<TransactionWork<Value>>, Fault> {
    let mut route = routing::handlers(
        db,
        input.project,
        Some(input.task),
        None,
        Audience::All,
        Some(&actor.issuer),
    )
    .await?;
    route
        .targets
        .retain(|_, target| matches!(target.role, "handler" | "triage_orchestrator"));
    if !requires_pickup && route.targets.is_empty() {
        return Ok(None);
    }
    route.pickup = route.targets.is_empty();
    let mut write = Write {
        project: input.project,
        actor: Actor {
            principal: actor.principal.clone(),
            session: actor.proof.is_none().then(|| actor.issuer.clone()),
            generation: actor.proof.is_none().then_some(actor.generation),
            proof: actor.proof,
            grant: None,
            kind: if actor.proof.is_some() {
                "owner"
            } else {
                "worker"
            },
        },
        events: Vec::new(),
    };
    let mut details = details;
    details["protected_notice"] = json!(input.kind.wire());
    let value = append(
        db,
        &mut write,
        Note::task_note(input.task, input.body, details),
        route,
    )
    .await?;
    Ok(Some(write.done(value)))
}

pub struct ProtectedNote<'a> {
    pub task: &'a str,
    pub body: &'a str,
    pub kind: ProtectedNotice,
    pub details: Value,
    pub requester: Option<(&'a str, i64)>,
}
pub async fn protected_note(
    db: &mut PgConnection,
    work: &mut Write<'_>,
    input: ProtectedNote<'_>,
) -> Result<Value, Fault> {
    let ProtectedNote {
        task,
        body,
        kind,
        details,
        requester,
    } = input;
    let mut route =
        routing::handlers(db, work.project, Some(task), None, Audience::All, None).await?;
    if let Some((session, generation)) = requester
        && let Some(target) = routing::recipient(db, work.project, session).await?
        && target.generation == generation
    {
        if route
            .stale
            .as_ref()
            .is_some_and(|entry| entry["recipient_session_id"] == session)
        {
            route.stale = None;
        }
        route.add(target.target("requester", None));
        // The live requester has its copy, so a later claimant gets none.
        route.pickup = false;
    }
    let mut details = details;
    details["protected_notice"] = json!(kind.wire());
    append(db, work, Note::task_note(task, body, details), route).await
}

pub(super) async fn append(
    db: &mut PgConnection,
    work: &mut Write<'_>,
    mut note: Note<'_>,
    route: routing::Route,
) -> Result<Value, Fault> {
    let message = route
        .message_id
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    if let Some(mut stale) = route.stale {
        stale["message_id"] = json!(message);
        note.details["delivery_omissions"] = json!([stale]);
    }
    note.details["handler_session_ids_at_send"] = json!(route.targets.keys().collect::<Vec<_>>());
    let authored = &work.actor;
    checklist_store_core::lock_record_order(db).await?;
    sqlx::query(
        "INSERT INTO checklist.messages(project_id,id,revision,task_id,triage_id,epic_id,reply_to,conversation_id,
                 author,author_session_id,author_kind,origin,owner_proof_id,kind,audience,effective_audience,
                 body,requires_action,pickup_pending,created_at,details,content_source)
         VALUES($1,$2,1,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,clock_timestamp(),$19,$20)",
    ).bind(work.project).bind(&message).bind(note.task).bind(note.triage).bind(note.epic)
        .bind(note.reply_to).bind(note.conversation).bind(&authored.principal).bind(&authored.session).bind(authored.kind)
        .bind(authored.origin()).bind(authored.proof).bind(note.kind).bind(note.audience.map(Audience::wire))
        .bind(note.audience.unwrap_or_default().wire()).bind(note.body).bind(note.direction)
        .bind(route.pickup).bind(note.details).bind(note.content_source).execute(&mut *db).await?;
    work.emit(
        &message,
        "message_saved",
        "message",
        1,
        json!({"task_id":note.task,"triage_id":note.triage}),
    );
    let targets: Vec<routing::Target> = route.targets.into_values().collect();
    let deliveries = Box::pin(queue_many(db, work, &message, targets)).await?;
    let mut result = reads::message(db, work.project, &message).await?;
    result["delivery_status"] = json!(match (deliveries.is_empty(), route.pickup) {
        (false, _) => "queued",
        (true, true) => "saved_for_pickup",
        (true, false) => "history_only",
    });
    result["deliveries"] = json!(deliveries);
    result["native_push"] = json!(false);
    Ok(result)
}

pub async fn rich_receipt(
    db: &mut PgConnection,
    message: Value,
    content: &str,
) -> Result<ReceiptBody, Error> {
    // Inline receipts go through Value and JSONB. The existing payload format
    // keeps the canonical number tokens intact on receipt replay.
    let raw = reads::raw_message(message, Some(content))?;
    let payload = checklist_store_admission::save_payload(db, raw.get().as_bytes()).await?;
    Ok(ReceiptBody::Payload(payload))
}

pub(super) async fn queue(
    db: &mut PgConnection,
    work: &mut Write<'_>,
    message: &str,
    target: routing::Target,
) -> Result<Option<Value>, Fault> {
    Ok(queue_many(db, work, message, vec![target])
        .await?
        .into_iter()
        .next())
}

async fn queue_many(
    db: &mut PgConnection,
    work: &mut Write<'_>,
    message: &str,
    targets: Vec<routing::Target>,
) -> Result<Vec<Value>, Fault> {
    if targets.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<String> = (0..targets.len())
        .map(|_| Uuid::new_v4().to_string())
        .collect();
    let inserted =
        reads::insert_deliveries_batch(db, work.project, message, &ids, &targets).await?;
    let ordered: Vec<&str> = ids
        .iter()
        .filter(|id| inserted.contains(*id))
        .map(String::as_str)
        .collect();
    if ordered.is_empty() {
        return Ok(Vec::new());
    }
    for &delivery in &ordered {
        work.emit(
            delivery,
            "message_delivery_queued",
            "delivery",
            1,
            json!({"message_id":message}),
        );
    }
    let mut map = reads::deliveries_many(db, work.project, &ordered).await?;
    ordered
        .into_iter()
        .map(|d| map.remove(d).ok_or_else(|| Fault::code("NOT_FOUND")))
        .collect()
}
