use super::{mentions, reads, rich_content, routing, *};
use crate::media_decisions::{self, Fault as MediaFault, TerminalMediaNotes};
use checklist_domain::communication::{Audience, ProtectedNotice, Recipient};
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Send {
    body: String,
    #[serde(default, deserialize_with = "content_field")]
    content: Option<String>,
    task_id: Option<String>,
    triage_id: Option<String>,
    epic_id: Option<String>,
    kind: Option<String>,
    audience: Option<Audience>,
    expected_recipient_generation: Option<String>,
    expected_attempt_id: Option<String>,
    #[serde(default, deserialize_with = "content_field")]
    expected_destination: Option<String>,
    reply_to: Option<String>,
    mention_target: Option<String>,
    correction_of: Option<String>,
    owner_request_ref: Option<Value>,
    #[serde(default)]
    requires_action: bool,
    #[serde(default)]
    expects_reply: bool,
    // Keep absent distinct from explicit null for the closed recipient field.
    #[serde(default, deserialize_with = "recipient_field")]
    recipient: Option<Recipient>,
}

fn content_field<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}

fn recipient_field<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Recipient>, D::Error> {
    Recipient::deserialize(d).map(Some)
}

struct Note<'a> {
    body: &'a str,
    task: Option<&'a str>,
    triage: Option<&'a str>,
    epic: Option<&'a str>,
    kind: &'a str,
    audience: Option<Audience>,
    direction: bool,
    reply_to: Option<&'a str>,
    conversation: Option<String>,
    details: Value,
    content_source: Option<String>,
}

pub(super) async fn send(
    db: &mut PgConnection,
    work: &mut Write<'_>,
    args: &Value,
) -> Result<Value, Fault> {
    let input: Send =
        serde_json::from_value(args.clone()).map_err(|_| Fault::code("INVALID_INPUT"))?;
    let body_value = Value::String(input.body);
    let body = string(&body_value, 65536, false)?;
    if input.requires_action && work.actor.proof.is_none() {
        return Err(Fault::code("HUMAN_CHANNEL_REQUIRED"));
    }
    let explicit = match &input.recipient {
        Some(Recipient::Session { session_id }) => Some(id(&json!(session_id))?.to_owned()),
        None => None,
    };
    let protected = input.requires_action || input.correction_of.is_some();
    if (explicit.is_some() && (input.audience.is_some() || protected))
        || (protected && input.audience.is_some_and(|a| a != Audience::All))
        || (input.triage_id.is_some() && input.epic_id.is_some())
        || (input.expected_recipient_generation.is_some()
            && (explicit.is_none() || work.actor.proof.is_none()))
    {
        return Err(Fault::code("INVALID_INPUT"));
    }

    let mut note = Note {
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
    if let Some(reference) = input.owner_request_ref {
        note.details["owner_request_ref"] = reference;
    }

    let project = work.project;
    if let Some(expected) = input.expected_destination.as_deref() {
        if work.actor.proof.is_none() || explicit.is_some() || input.epic_id.is_some()
            || input.task_id.is_some() == input.triage_id.is_some()
        {
            return Err(Fault::code("INVALID_INPUT"));
        }
        let subject = input.task_id.as_ref().or(input.triage_id.as_ref()).expect("one subject");
        let current = super::owner_note_destination(db, project, subject, input.task_id.is_some()).await?;
        if current["writable"] != true || current["token"] != expected {
            return Err(Fault::code("RECIPIENT_CHANGED"));
        }
    }
    let mut route = routing::Route::default();
    let reply = if let Some(original) = note.reply_to {
        Some(lock_original(db, project, original).await?)
    } else {
        None
    };
    let bounded_reply = reply.as_ref().is_some_and(|r| {
        r.details["reply_allowed"] == true || r.conversation.is_some() || r.task.is_none()
    });
    if let Some(original) = reply.as_ref() {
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
    let composer = work.actor.proof.is_some()
        && explicit.is_some()
        && input.expected_recipient_generation.is_some();
    let ordinary = !protected && !bounded_reply && explicit.is_none() && note.task.is_some();
    if input.mention_target.is_some()
        && (!ordinary || note.audience.is_some() || input.triage_id.is_some() || input.epic_id.is_some())
    {
        return Err(Fault::code("INVALID_INPUT"));
    }
    if ordinary && input.mention_target.is_none() {
        mentions::require_unmentioned(body)?;
    }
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
    if let Some(content) = input.content.as_ref() {
        let source = serde_json::from_str(content).map_err(|_| Fault::code("INVALID_INPUT"))?;
        let envelope = rich_content::validate(&source, content, body)?;
        for media in envelope.media {
            let valid: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM checklist.attachments WHERE project_id=$1
                  AND task_id=$2 AND id=$3 AND sha256=$4)",
            )
            .bind(project)
            .bind(note.task)
            .bind(media.attachment)
            .bind(media.digest.as_bytes())
            .fetch_one(&mut *db)
            .await?;
            if !valid {
                return Err(Fault::Rule(
                    "CONTENT_REFERENCE_UNAVAILABLE",
                    json!({"path":"content.blocks","block_id":media.block}),
                ));
            }
        }
        note.details["content_schema_version"] = json!(1);
        note.details["content_digest"] = json!(envelope.digest);
        note.content_source = Some(content.clone());
    }
    if let Some(token) = input.mention_target.as_deref() {
        let task = note.task.ok_or_else(|| Fault::code("INVALID_INPUT"))?;
        let prepared = mentions::consume(db, work, task, note.reply_to, body, token).await?;
        note.details["mentions"] = prepared.references;
        note.details["ordinary_routing"] = json!(if note.reply_to.is_some() { "tagged_reply" } else { "tagged_top_level" });
        route = prepared.route;
    } else if let Some(original) = reply.as_ref().filter(|_| bounded_reply) {
        route = reply_route(db, work, original, explicit.as_deref(), input.expects_reply).await?;
    } else if let Some(session) = explicit.as_deref() {
        let expected = input
            .expected_recipient_generation
            .as_ref()
            .map(|s| positive_string(&json!(s)))
            .transpose()?;
        let current = routing::recipient(db, project, session)
            .await?
            .ok_or_else(|| {
                Fault::code(if expected.is_some() {
                    "RECIPIENT_CHANGED"
                } else {
                    "FORBIDDEN"
                })
            })?;
        if expected.is_some_and(|expected| expected != current.generation) {
            return Err(Fault::code("RECIPIENT_CHANGED"));
        }
        route.add(current.target("recipient", None));
    } else if note.task.is_some() || note.triage.is_some() {
        route = routing::handlers(
            db,
            project,
            note.task,
            note.triage.filter(|_| note.task.is_none()),
            if protected {
                Audience::All
            } else {
                note.audience.unwrap_or_default()
            },
            work.actor.session.as_deref(),
        )
        .await?;
    } else {
        return Err(Fault::code("INVALID_INPUT"));
    }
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

    if input.expects_reply && !bounded_reply {
        let target = explicit
            .as_ref()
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
    if let Some(original) = reply.as_ref().filter(|_| bounded_reply) {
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
    append(db, work, note, route).await
}

pub(super) async fn ticket(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<Value, Fault> {
    let row = sqlx::query_scalar(
        "SELECT jsonb_build_object('active_attempt_id',t.active_attempt_id,'key',t.key,
                 'category',s.category,'trashed',t.trashed,'archived',t.archived)
         FROM checklist.tickets t LEFT JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
         WHERE t.project_id=$1 AND t.id=$2 AND NOT t.purged FOR UPDATE OF t",
    ).bind(project).bind(task).fetch_optional(db).await?;
    row.ok_or_else(|| Fault::code("NOT_FOUND"))
}

#[derive(sqlx::FromRow)]
struct Original {
    id: String,
    revision: i64,
    task: Option<String>,
    triage: Option<String>,
    epic: Option<String>,
    conversation: Option<String>,
    author: String,
    author_kind: String,
    origin: String,
    direction: bool,
    details: Value,
}

async fn lock_original(
    db: &mut PgConnection,
    project: &str,
    original: &str,
) -> Result<Original, Fault> {
    sqlx::query_as(
        "SELECT id::text,revision::bigint,task_id::text AS task,
         COALESCE(triage_id::text,details->>'triage_id') AS triage,
         COALESCE(epic_id::text,details->>'epic_id') AS epic,conversation_id::text AS conversation,
         author::text,author_kind,origin,
         requires_action AS direction,details
         FROM checklist.messages WHERE project_id=$1 AND id=$2 FOR UPDATE",
    )
    .bind(project)
    .bind(original)
    .fetch_optional(db)
    .await?
    .ok_or_else(|| Fault::code("NOT_FOUND"))
}

pub(super) async fn ordinary_reply_scope(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    reply_to: Option<&str>,
) -> Result<(), Fault> {
    if let Some(reply) = reply_to {
        let original = lock_original(db, project, reply).await?;
        if original.task.as_deref() != Some(task)
            || original.conversation.is_some()
            || original.details["reply_allowed"] == true
        {
            return Err(Fault::code("INVALID_INPUT"));
        }
    }
    Ok(())
}

async fn reply_route(
    db: &mut PgConnection,
    work: &mut Write<'_>,
    original: &Original,
    explicit: Option<&str>,
    expects_reply: bool,
) -> Result<routing::Route, Fault> {
    let (session, generation) = work.actor.worker()?;
    let generation = generation.to_string();
    let details = &original.details;
    let sender = details["reply_sender_session_id"].as_str();
    if sender == Some("human") && explicit.is_some() {
        return Err(Fault::code("INVALID_INPUT"));
    }
    if details["reply_recipient_session_id"] != session
        || details["reply_recipient_authorization_generation"] != generation
        || work.actor.grant.is_none()
        || details["reply_recipient_grant"] != json!(work.actor.grant)
        || details["reply_allowed"] != true
        || details["reply_used"] == true
        || expects_reply
    {
        return Err(Fault::code("FORBIDDEN"));
    }

    if let Some(conversation) = original.conversation.as_deref() {
        let valid: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM checklist.conversation_participants cp
              WHERE cp.project_id=$1 AND cp.conversation_id=$2 AND cp.session_id=$3 AND cp.generation::text=$4)",
        ).bind(work.project).bind(conversation).bind(session).bind(&generation).fetch_one(&mut *db).await?;
        if !valid {
            return Err(Fault::code("FORBIDDEN"));
        }
    }

    let mut route = routing::Route::default();
    if let Some(sender) = sender.filter(|s| *s != "human") {
        if explicit != Some(sender) {
            return Err(Fault::code("FORBIDDEN"));
        }
        let pinned: routing::ReplyGrant =
            serde_json::from_value(details["reply_sender_grant"].clone())
                .map_err(|_| Fault::code("FORBIDDEN"))?;
        let recipient = if pinned.designation.is_some() {
            routing::designated_recipient(db, sender).await?
        } else {
            routing::live_session(db, work.project, sender, Some("session_inbox")).await?
        }
        .ok_or_else(|| Fault::code("FORBIDDEN"))?;
        if recipient.grant() != pinned
            || positive_string(&details["reply_sender_authorization_generation"]).ok()
                != Some(recipient.generation)
        {
            return Err(Fault::code("FORBIDDEN"));
        }
        if let Some(conversation) = original.conversation.as_deref() {
            let valid: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM checklist.conversation_participants cp
                 WHERE cp.project_id=$1 AND cp.conversation_id=$2 AND cp.session_id=$3 AND cp.generation=$4)",
            ).bind(work.project).bind(conversation).bind(sender).bind(recipient.generation)
              .fetch_one(&mut *db).await?;
            if !valid {
                return Err(Fault::code("FORBIDDEN"));
            }
        }
        route.add(recipient.target("recipient", None));
    }
    Ok(route)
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
) -> Result<TransactionWork<Value>, crate::projects::ReadError> {
    if input.kind == ProtectedNotice::HumanAnswer {
        return Err(Error::Unauthorized.into());
    }
    crate::projects::lock_project_work(db, input.project).await?;
    ticket(db, input.project, input.task).await?;
    let mut write = Write {
        project: input.project,
        actor: Actor::system(),
        events: Vec::new(),
    };
    let value = protected_note(
        db,
        &mut write,
        input.task,
        input.body,
        input.kind,
        json!({}),
        None,
    )
    .await?;
    Ok(write.done(value))
}

pub(crate) async fn append_verdict(
    db: &mut PgConnection,
    input: ProtectedMessage<'_>,
    actor: &crate::projects::Actor,
    details: Value,
    requires_pickup: bool,
) -> Result<Option<TransactionWork<Value>>, Fault> {
    let mut route = routing::handlers(
        db, input.project, Some(input.task), None, Audience::All, Some(&actor.issuer),
    ).await?;
    route.targets.retain(|_, target| matches!(target.role, "handler" | "triage_orchestrator"));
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
            kind: if actor.proof.is_some() { "owner" } else { "worker" },
        },
        events: Vec::new(),
    };
    let mut details = details;
    details["protected_notice"] = json!(input.kind.wire());
    let value = append(db, &mut write, Note {
        body: input.body,
        task: Some(input.task),
        triage: None,
        epic: None,
        kind: "note",
        audience: None,
        direction: false,
        reply_to: None,
        conversation: None,
        details,
        content_source: None,
    }, route).await?;
    Ok(Some(write.done(value)))
}

pub(crate) async fn terminate_ticket_media(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<Vec<EventDraft>, Fault> {
    media_decisions::ticket_terminated(db, project, task, &TerminalNotes)
        .await
        .map_err(|fault| match fault {
            MediaFault::Auth(error) => Fault::Store(error.into()),
            MediaFault::Rule(code, details) => Fault::Rule(code, details),
        })
}

pub(crate) struct TerminalNotes;

#[derive(Deserialize, Serialize)]
struct TerminalNoteFence {
    project: String,
    task: String,
    session: String,
    generation: i64,
    grant: routing::ReplyGrant,
    triage: String,
}

impl TerminalMediaNotes for TerminalNotes {
    async fn current(
        &self,
        db: &mut PgConnection,
        project: &str,
        task: &str,
    ) -> Result<Option<Value>, MediaFault> {
        let route =
            match routing::handlers(db, project, Some(task), None, Audience::Orchestrator, None)
                .await
            {
                Ok(route) => route,
                Err(Fault::Rule("TRIAGE_ORCHESTRATOR_REQUIRED" | "RECIPIENT_CHANGED", _)) => {
                    return Ok(None);
                }
                Err(fault) => return Err(media_fault(fault)),
            };
        let Some(target) = route
            .targets
            .into_values()
            .find(|target| target.role == "triage_orchestrator")
        else {
            return Ok(None);
        };
        let fence = TerminalNoteFence {
            project: project.to_owned(),
            task: task.to_owned(),
            session: target.session,
            generation: target.generation,
            grant: target.grant,
            triage: target.triage.ok_or(Error::Conflict)?,
        };
        let value = serde_json::to_value(fence).map_err(|_| Error::Conflict)?;
        Ok(Some(value))
    }

    async fn append(
        &self,
        db: &mut PgConnection,
        project: &str,
        task: &str,
        body: &str,
        fence: Option<&Value>,
    ) -> Result<TransactionWork<String>, MediaFault> {
        let mut route = routing::Route::default();
        // A former orchestrator can receive the warning while its original receiving grant remains current.
        if let Some(fence) = fence.and_then(|value| TerminalNoteFence::deserialize(value).ok())
            && fence.project == project
            && fence.task == task
            && routing::check_delivery_recipient(
                db,
                project,
                &fence.session,
                fence.generation,
                fence.grant,
            )
            .await?
        {
            route.add(routing::Target {
                session: fence.session,
                display: String::new(),
                generation: fence.generation,
                role: "triage_orchestrator",
                attempt: None,
                grant: fence.grant,
                label: None,
                triage: Some(fence.triage),
                orchestration: None,
            });
        }
        route.pickup = route.targets.is_empty();
        let mut write = Write {
            project,
            actor: Actor::system(),
            events: Vec::new(),
        };
        let note = Note {
            body,
            task: Some(task),
            triage: None,
            epic: None,
            kind: "note",
            audience: Some(Audience::Orchestrator),
            direction: false,
            reply_to: None,
            conversation: None,
            details: json!({}),
            content_source: None,
        };
        let result = append(db, &mut write, note, route)
            .await
            .map_err(media_fault)?;
        let message = result["id"].as_str().ok_or(Error::Conflict)?.to_owned();
        Ok(write.done(message))
    }
}

fn media_fault(fault: Fault) -> MediaFault {
    match fault {
        Fault::Store(error) => MediaFault::Auth(error.into()),
        Fault::Rule(code, details) => MediaFault::Rule(code, details),
    }
}

pub(super) async fn protected_note(
    db: &mut PgConnection,
    work: &mut Write<'_>,
    task: &str,
    body: &str,
    kind: ProtectedNotice,
    details: Value,
    requester: Option<(&str, i64)>,
) -> Result<Value, Fault> {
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
    }
    let mut details = details;
    details["protected_notice"] = json!(kind.wire());
    append(
        db,
        work,
        Note {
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
        },
        route,
    )
    .await
}

async fn append(
    db: &mut PgConnection,
    work: &mut Write<'_>,
    mut note: Note<'_>,
    route: routing::Route,
) -> Result<Value, Fault> {
    let message = route.message_id.unwrap_or_else(|| Uuid::new_v4().to_string());
    if let Some(mut stale) = route.stale {
        stale["message_id"] = json!(message);
        note.details["delivery_omissions"] = json!([stale]);
    }
    note.details["handler_session_ids_at_send"] = json!(route.targets.keys().collect::<Vec<_>>());
    let authored = &work.actor;
    crate::base::lock_record_order(db).await?;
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
    let mut deliveries = Vec::with_capacity(route.targets.len());
    for target in route.targets.into_values() {
        if let Some(delivery) = queue(db, work, &message, target).await? {
            deliveries.push(delivery);
        }
    }
    let mut result = reads::message(db, work.project, &message).await?;
    result["delivery_status"] = json!(if deliveries.is_empty() {
        "saved_for_pickup"
    } else {
        "queued"
    });
    result["deliveries"] = json!(deliveries);
    result["native_push"] = json!(false);
    Ok(result)
}

pub(super) async fn rich_receipt(
    db: &mut PgConnection,
    message: Value,
    content: &str,
) -> Result<ReceiptBody, Error> {
    // Inline receipts go through Value and JSONB. The existing payload format
    // keeps the canonical number tokens intact on receipt replay.
    let raw = reads::raw_message(message, Some(content))?;
    let payload = crate::media_authoring::records::save_payload(db, raw.get().as_bytes()).await?;
    Ok(ReceiptBody::Payload(payload))
}

async fn queue(
    db: &mut PgConnection,
    work: &mut Write<'_>,
    message: &str,
    target: routing::Target,
) -> Result<Option<Value>, Fault> {
    let delivery = Uuid::new_v4().to_string();
    crate::base::lock_record_order(db).await?;
    let inserted = sqlx::query(
        "INSERT INTO checklist.deliveries(project_id,id,revision,message_id,recipient_session_id,recipient_generation,
              recipient_attempt_id,recipient_role,state,push_state,created_at,external_outcome,details)
         VALUES ($1,$2,1,$3,$4,$5,$6,$7,'queued','unavailable',clock_timestamp(),'never_dispatched',
                 jsonb_strip_nulls(jsonb_build_object('live_copy',true,'recipient_designation_id',$8::uuid,
                                               'label',$9::text,'triage_id',$10::text,
                                               'recipient_grant',$11::jsonb)))
         ON CONFLICT (project_id,message_id,recipient_session_id,recipient_generation)
           WHERE details @> '{\"live_copy\":true}' DO NOTHING",
    ).bind(work.project).bind(&delivery).bind(message).bind(&target.session).bind(target.generation)
        .bind(target.attempt).bind(target.role).bind(target.grant.designation.map(|fence| fence.id))
        .bind(target.label).bind(target.triage).bind(sqlx::types::Json(target.grant))
        .execute(&mut *db).await?.rows_affected();
    if inserted == 0 {
        return Ok(None);
    }
    work.emit(
        &delivery,
        "message_delivery_queued",
        "delivery",
        1,
        json!({"message_id":message}),
    );
    Ok(Some(reads::delivery(db, work.project, &delivery).await?))
}

pub(super) async fn ack(
    db: &mut PgConnection,
    work: &mut Write<'_>,
    args: &Value,
) -> Result<Value, Fault> {
    let (session, generation) = work.actor.worker()?;
    let recipient = routing::recipient(db, work.project, session)
        .await?
        .filter(|s| s.generation == generation)
        .ok_or_else(|| Fault::code("FORBIDDEN"))?;
    let delivery = required_id(args, "delivery_id")?;
    let stage = optional_text(args, "stage", 32)?.unwrap_or("acknowledged");
    let reaction = optional_text(args, "reaction", 32)?;
    if !matches!(stage, "acknowledged" | "addressed")
        || reaction.is_some_and(|r| {
            !matches!(
                r,
                "thumbs_up" | "thumbs_down" | "done" | "looking" | "question"
            )
        })
    {
        return Err(Fault::code("INVALID_INPUT"));
    }
    let row: (String, String, Value) = sqlx::query_as(
        "SELECT d.message_id::text,d.state,d.details FROM checklist.deliveries d
         JOIN checklist.messages m ON m.project_id=d.project_id AND m.id=d.message_id
         LEFT JOIN checklist.tickets t ON t.project_id=m.project_id AND t.id=m.task_id
         WHERE d.project_id=$1 AND d.id=$2 AND d.recipient_session_id=$3 AND d.recipient_generation=$4
           AND d.details->>'recipient_designation_id' IS NOT DISTINCT FROM $5::uuid::text
           AND (NOT(d.details ? 'recipient_grant') OR d.details->'recipient_grant'=jsonb_strip_nulls($6::jsonb))
           AND NOT COALESCE(t.purged,false) AND d.state IN ('queued','acknowledged','addressed') AND
             (m.conversation_id IS NULL OR EXISTS (SELECT 1 FROM checklist.conversation_participants c
                WHERE c.project_id=m.project_id AND c.conversation_id=m.conversation_id
                 AND c.session_id=$3 AND c.generation=$4)) FOR UPDATE OF d",
    )
    .bind(work.project)
    .bind(delivery)
    .bind(session)
    .bind(generation)
    .bind(recipient.designation.map(|fence| fence.id))
    .bind(json!(recipient.grant()))
    .fetch_optional(&mut *db)
    .await?
    .ok_or_else(|| Fault::code("FORBIDDEN"))?;
    if row.1 == "addressed"
        && stage == "acknowledged"
        && reaction.is_none_or(|reaction| row.2["reaction"] == reaction)
    {
        return reads::delivery(db, work.project, delivery).await;
    }

    let mut details = json!({});
    if stage == "addressed" {
        let original = lock_original(db, work.project, &row.0).await?;
        let attempt = direction_evidence(db, work, &original, &args["response_ref"]).await?;
        let disposition = save_disposition(
            db,
            work,
            &original,
            "addressed",
            Some(&attempt),
            json!({"response_ref":args["response_ref"],"delivery_id":delivery}),
        )
        .await?;
        details["disposition_id"] = disposition["id"].clone();
        details["addressed_at"] = json!(time::OffsetDateTime::now_utc().unix_timestamp());
    }
    if let Some(reaction) = reaction {
        details["reaction"] = json!(reaction);
        details["reaction_at"] = json!(time::OffsetDateTime::now_utc().unix_timestamp());
    }
    let new_revision: i64 = sqlx::query_scalar(
        "UPDATE checklist.deliveries SET revision=revision+1, state=CASE WHEN state='addressed' THEN state ELSE $3 END,
            acknowledged_at=COALESCE(acknowledged_at,clock_timestamp()),updated_at=clock_timestamp(),
            details=details || $4::jsonb WHERE project_id=$1 AND id=$2 RETURNING revision::bigint",
    ).bind(work.project).bind(delivery).bind(stage).bind(details).fetch_one(&mut *db).await?;
    let event = if stage == "addressed" {
        "message_addressed"
    } else {
        "message_acknowledged"
    };
    work.emit(
        delivery,
        event,
        "delivery",
        new_revision,
        json!({"message_id":row.0}),
    );
    reads::delivery(db, work.project, delivery).await
}

pub(super) async fn waive(
    db: &mut PgConnection,
    work: &mut Write<'_>,
    args: &Value,
) -> Result<Value, Fault> {
    work.settings_edit(db).await?;
    let original = lock_original(db, work.project, required_id(args, "message_id")?).await?;
    crate::projects::revision(args, original.revision)?;
    let reason = required_text(args, "reason", 4000)?;
    save_disposition(
        db,
        work,
        &original,
        "waived",
        None,
        json!({"reason":reason}),
    )
    .await
}

async fn save_disposition(
    db: &mut PgConnection,
    work: &mut Write<'_>,
    original: &Original,
    state: &str,
    attempt: Option<&str>,
    mut details: Value,
) -> Result<Value, Fault> {
    if !original.direction || original.origin != "owner_verified" {
        return Err(Fault::code("INVALID_INPUT"));
    }
    let task = original
        .task
        .as_deref()
        .ok_or_else(|| Fault::code("INVALID_INPUT"))?;
    let disposition = Uuid::new_v4().to_string();
    details["session_id"] = json!(work.actor.session.as_deref().unwrap_or("human"));
    details["origin"] = json!(if work.actor.proof.is_some() {
        "human_ui"
    } else {
        "agent"
    });
    if state == "waived" {
        details["waiver_kind"] = json!(if work.actor.proof.is_some() {
            "owner_waiver"
        } else {
            "agent_waiver"
        });
    }
    sqlx::query(
        "INSERT INTO checklist.direction_dispositions
            (project_id,id,revision,task_id,direction_id,attempt_id,disposition,actor,created_at,details)
         VALUES ($1,$2,1,$3,$4,$5,$6,$7,clock_timestamp(),$8)",
    ).bind(work.project).bind(&disposition).bind(task).bind(&original.id).bind(attempt)
      .bind(state).bind(&work.actor.principal).bind(&details).execute(&mut *db).await?;
    sqlx::query("UPDATE checklist.messages SET revision=revision+1,details=details || $3::jsonb WHERE project_id=$1 AND id=$2")
        .bind(work.project).bind(&original.id)
        .bind(json!({"addressed":true,"disposition_id":disposition,"disposition_state":state}))
        .execute(&mut *db).await?;
    work.emit(
        &original.id,
        if state == "addressed" {
            "direction_addressed"
        } else {
            "direction_waived"
        },
        "message",
        original.revision + 1,
        json!({"disposition_id":disposition,"task_id":task}),
    );
    Ok(
        json!({"id":disposition,"project_id":work.project,"task_id":task,"message_id":original.id,
        "state":state,"attempt_id":attempt,"actor":work.actor.principal,"revision":1}),
    )
}

async fn direction_evidence(
    db: &mut PgConnection,
    work: &Write<'_>,
    original: &Original,
    evidence: &Value,
) -> Result<String, Fault> {
    let missing = || Fault::code("DIRECTION_EVIDENCE_REQUIRED");
    let id = evidence["id"].as_str().ok_or_else(missing)?;
    let kind = evidence["kind"].as_str().ok_or_else(missing)?;
    let task = original.task.as_deref().ok_or_else(missing)?;
    let (session, generation) = work.actor.worker()?;
    let attempt: String = sqlx::query_scalar(
        "SELECT a.id::text FROM checklist.tickets t JOIN checklist.attempts a
           ON a.project_id=t.project_id AND a.task_id=t.id AND a.id=t.active_attempt_id
         WHERE t.project_id=$1 AND t.id=$2 AND a.state='active'
           AND a.session_id=$3 AND a.authorization_generation=$4 AND a.principal=$5",
    )
    .bind(work.project)
    .bind(task)
    .bind(session)
    .bind(generation)
    .bind(&work.actor.principal)
    .fetch_optional(&mut *db)
    .await?
    .ok_or_else(|| Fault::code("FORBIDDEN"))?;
    let valid: bool = match kind {
        "message" => sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM checklist.messages m JOIN checklist.messages d
                       ON d.project_id=m.project_id AND d.id=m.reply_to
              WHERE m.project_id=$1 AND m.task_id=$2 AND m.id=$3 AND m.author_session_id=$4
                AND m.author=$5 AND d.id=$6 AND m.storage_order>d.storage_order)",
        ).bind(work.project).bind(task).bind(id).bind(session).bind(&work.actor.principal)
          .bind(&original.id).fetch_one(&mut *db).await?,
        "checkpoint" => sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM checklist.workflow_records w JOIN checklist.messages m ON m.project_id=w.project_id
              WHERE w.project_id=$1 AND w.task_id=$2 AND w.id=$3 AND w.family='checkpoint'
                AND w.parent_id=$4 AND w.actor=$5 AND m.id=$6 AND w.created_at>m.created_at
                AND (w.details->'direction_ids') ? m.id::text)",
        ).bind(work.project).bind(task).bind(id).bind(&attempt).bind(&work.actor.principal)
          .bind(&original.id).fetch_one(db).await?,
        "manifest" => sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM checklist.manifests v JOIN checklist.attempts a
                ON a.project_id=v.project_id AND a.task_id=v.task_id AND a.id=v.attempt_id
              JOIN checklist.messages m ON m.project_id=v.project_id AND m.task_id=v.task_id
              WHERE v.project_id=$1 AND v.task_id=$2 AND v.id=$3 AND a.session_id=$4
                AND a.principal=$5 AND m.id=$6 AND v.created_at>m.created_at
                AND (v.details->'evidence'->'direction_ids') ? m.id::text)",
        ).bind(work.project).bind(task).bind(id).bind(session).bind(&work.actor.principal)
          .bind(&original.id).fetch_one(db).await?,
        _ => false,
    };
    if !valid {
        return Err(missing());
    }
    Ok(attempt)
}

/// Materialize up to 50 eligible saved notes during handler/Triage pickup.
/// A resume with its exact orchestration can also materialize its stale omissions.
pub async fn pickup(
    db: &mut PgConnection,
    project: &str,
    task: Option<&str>,
    triage: Option<&str>,
    session: &str,
) -> Result<TransactionWork<Value>, crate::projects::ReadError> {
    crate::projects::lock_project_work(db, project).await?;
    let Some(live) = routing::recipient(db, project, session).await? else {
        return Err(Error::Unauthorized.into());
    };
    let route = routing::handlers(db, project, task, triage, Audience::All, None).await?;
    let Some(target) = route.targets.get(session) else {
        return Err(Error::Unauthorized.into());
    };
    if target.generation != live.generation {
        return Err(Error::Unauthorized.into());
    }
    let mut work = Write {
        project,
        actor: Actor::system(),
        events: Vec::new(),
    };
    let messages = sqlx::query_as::<_, (String, bool)>(
        "WITH RECURSIVE resumed AS (
            SELECT o.id,o.triage_id,o.authorization_generation,o.details,ARRAY[o.id] AS ancestry
            FROM checklist.triage_orchestrations o
            WHERE o.project_id=$1 AND o.triage_id=$3 AND o.session_id=$5 AND o.ended_at IS NULL
              AND o.authorization_generation=$6 AND o.state='active' AND $4='triage_orchestrator'
            UNION ALL
            SELECT o.id,o.triage_id,o.authorization_generation,o.details,r.ancestry||o.id
            FROM resumed r JOIN checklist.triage_orchestrations o
              ON o.project_id=$1 AND o.triage_id=r.triage_id AND o.session_id=$5 AND o.state='resumed'
             AND o.id=r.details->>'resumed_from_orchestration_id'
            WHERE NOT o.id=ANY(r.ancestry)
          ), eligible AS (
            SELECT m.id,m.storage_order,
               m.pickup_pending AND (m.task_id=$2 OR
                  ($3::text IS NOT NULL AND m.triage_id=$3 AND m.task_id IS NULL) OR
                  ($3::text IS NOT NULL AND EXISTS (SELECT 1 FROM checklist.triage_memberships tm
                    WHERE tm.project_id=m.project_id AND tm.task_id=m.task_id AND tm.triage_id=$3
                      AND tm.exited_at IS NULL))) AS saved,
               EXISTS (SELECT 1 FROM jsonb_array_elements(CASE
                    WHEN jsonb_typeof(m.details->'delivery_omissions')='array'
                    THEN m.details->'delivery_omissions' ELSE '[]'::jsonb END) omission
                 JOIN resumed r ON r.id=omission->>'orchestration_id' AND r.triage_id=omission->>'triage_id'
                   AND r.authorization_generation::text=omission->>'binding_authorization_generation'
                 WHERE omission->>'recipient_session_id'=$5
                   AND omission->>'state'='not_delivered_binding_stale' AND cardinality(r.ancestry)>1) AS missed
            FROM checklist.messages m
            WHERE m.project_id=$1
              AND (m.pickup_pending OR ($4='triage_orchestrator' AND m.details ? 'delivery_omissions'))
              AND m.author_session_id IS DISTINCT FROM $5
              AND (m.requires_action OR m.effective_audience='all' OR
                   m.effective_audience=CASE WHEN $4='triage_orchestrator' THEN 'orchestrator' ELSE 'holder' END)
              AND NOT EXISTS (SELECT 1 FROM checklist.deliveries d WHERE d.project_id=m.project_id
                             AND d.message_id=m.id AND d.recipient_session_id=$5)
          ), selected AS (
            (SELECT id,true AS saved,storage_order FROM eligible WHERE saved ORDER BY storage_order LIMIT 51)
            UNION ALL
            (SELECT id,false AS saved,storage_order FROM eligible WHERE missed AND NOT COALESCE(saved,false)
               ORDER BY storage_order LIMIT 51)
          )
          SELECT id::text,saved FROM selected ORDER BY storage_order",
    ).bind(project).bind(task).bind(triage).bind(target.role).bind(session).bind(live.generation)
      .fetch_all(&mut *db).await?;

    let mut saved = Vec::new();
    let mut missed = Vec::new();
    let mut more_saved = false;
    let mut more_missed = false;
    for (message, pending) in &messages {
        let (list, more) = if *pending {
            (&mut saved, &mut more_saved)
        } else {
            (&mut missed, &mut more_missed)
        };
        if list.len() == 50 {
            *more = true;
            continue;
        }
        let Some(delivery) = queue(db, &mut work, message, target.clone()).await? else {
            continue;
        };
        if *pending {
            let revision: i64 = sqlx::query_scalar(
                "UPDATE checklist.messages SET pickup_pending=false,revision=revision+1
                 WHERE project_id=$1 AND id=$2 RETURNING revision::bigint",
            )
            .bind(project)
            .bind(message)
            .fetch_one(&mut *db)
            .await?;
            work.emit(
                message,
                "message_pickup_materialized",
                "message",
                revision,
                json!({}),
            );
        }
        list.push(delivery);
    }
    Ok(work.done(
        json!({"saved_notes_delivered":saved,"missed_notes_delivered":missed,
                        "saved_note_delivery_has_more":more_saved,"missed_note_delivery_has_more":more_missed}),
    ))
}
