mod finalization;
mod pickup_notice;
mod routing_phase;
mod validation;
use super::expected_reply::{self, ExpectedReplyFrom};
use super::reply::Original;
use super::semantics::{self, EvidenceRef, SemanticsInput};
use super::{
    disposition::save_disposition,
    persist::{Note, append},
    reply::{lock_original, reply_route},
    *,
};
pub use pickup_notice::{NativeRefusalNotice, native_refusal_notice};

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
    expected_reply_from: Option<ExpectedReplyFrom>,
    expected_reply_action: Option<String>,
    purpose: Option<String>,
    action_requested: Option<String>,
    #[serde(default)]
    related_task_ids: Vec<String>,
    #[serde(default)]
    evidence_refs: Vec<EvidenceRef>,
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

pub async fn send(
    db: &mut PgConnection,
    work: &mut Write<'_>,
    args: &Value,
) -> Result<Value, Fault> {
    let mut input: Send =
        serde_json::from_value(args.clone()).map_err(|_| Fault::code("INVALID_INPUT"))?;
    let body_value = Value::String(std::mem::take(&mut input.body));
    let body = string(&body_value, 65536, false)?;
    if input.requires_action && work.actor.proof.is_none() {
        return Err(Fault::code("HUMAN_CHANNEL_REQUIRED"));
    }
    let explicit = match &input.recipient {
        Some(Recipient::Session { session_id }) => Some(id(&json!(session_id))?.to_owned()),
        None => None,
    };
    let protected = validation::flags(&input, work, explicit.as_deref())?;
    let owner_request_ref = input.owner_request_ref.take();
    let mut note = prepare_note(
        db,
        work,
        &input,
        (body, owner_request_ref, explicit.as_deref()),
    )
    .await?;
    let reply = if let Some(original) = note.reply_to {
        Some(lock_original(db, work.project, original).await?)
    } else {
        None
    };
    expected_reply::guard_reply_loop(input.expects_reply, reply.as_ref())?;
    let tracked_reply = expected_reply::is_tracked_reply(
        reply.as_ref(),
        work.actor.session.as_deref(),
        explicit.as_deref(),
        input.expected_reply_action.as_deref(),
    );
    let bounded_reply = !tracked_reply && is_bounded_reply(reply.as_ref());
    validation::attach_reply(
        &mut note,
        reply.as_ref(),
        bounded_reply,
        input.expected_reply_action.is_some(),
    )?;
    deliver(
        db,
        work,
        &input,
        note,
        explicit.as_deref(),
        Routing {
            protected,
            bounded_reply,
            tracked_reply,
            reply: reply.as_ref(),
        },
    )
    .await
}

async fn prepare_note<'a>(
    db: &mut PgConnection,
    work: &Write<'_>,
    input: &'a Send,
    (body, owner_request_ref, explicit): (&'a str, Option<Value>, Option<&str>),
) -> Result<Note<'a>, Fault> {
    expected_reply::validate_inputs(
        input.expects_reply,
        input.expected_reply_from.as_ref(),
        input.expected_reply_action.as_deref(),
        input.reply_to.as_deref(),
    )?;
    let mut note = validation::note(input, body)?;
    if let Some(reference) = owner_request_ref {
        note.details["owner_request_ref"] = reference;
    }
    semantics::attach(
        db,
        work,
        SemanticsInput {
            purpose: input.purpose.as_deref(),
            action_requested: input.action_requested.as_deref(),
            related_task_ids: &input.related_task_ids,
            evidence_refs: &input.evidence_refs,
        },
        &mut note,
    )
    .await?;
    validation::destination(db, work, input, explicit).await?;
    Ok(note)
}

fn is_bounded_reply(reply: Option<&Original>) -> bool {
    reply.is_some_and(|r| {
        r.details["reply_allowed"] == true
            || r.conversation.is_some()
            || (r.task.is_none() && r.triage.is_none())
    })
}

pub async fn ticket(db: &mut PgConnection, project: &str, task: &str) -> Result<Value, Fault> {
    let row = sqlx::query_scalar(
        "SELECT jsonb_build_object('active_attempt_id',t.active_attempt_id,'key',t.key,
                 'category',s.category,'trashed',t.trashed,'archived',t.archived)
         FROM checklist.tickets t LEFT JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
         WHERE t.project_id=$1 AND t.id=$2 AND NOT t.purged FOR UPDATE OF t",
    ).bind(project).bind(task).fetch_optional(db).await?;
    row.ok_or_else(|| Fault::code("NOT_FOUND"))
}

async fn validate_note_content(
    db: &mut PgConnection,
    project: &str,
    note: &mut Note<'_>,
    content: &str,
) -> Result<(), Fault> {
    let source = serde_json::from_str(content).map_err(|_| Fault::code("INVALID_INPUT"))?;
    let envelope = rich_content::validate(&source, content, note.body)?;
    if !envelope.media.is_empty() {
        let (blocks, attachments, digests): (Vec<&str>, Vec<&str>, Vec<&[u8]>) = envelope
            .media
            .iter()
            .map(|m| (m.block, m.attachment, m.digest.as_bytes()))
            .fold(
                (Vec::new(), Vec::new(), Vec::new()),
                |(mut b, mut a, mut d), (block, att, dig)| {
                    b.push(block);
                    a.push(att);
                    d.push(dig);
                    (b, a, d)
                },
            );
        let invalid: Option<String> = sqlx::query_scalar(
            "SELECT u.block
             FROM unnest($3::text[], $4::text[], $5::bytea[]) WITH ORDINALITY AS u(block, att, digest, ord)
             LEFT JOIN checklist.attachments a
               ON a.project_id=$1 AND a.task_id=$2 AND a.id=u.att AND a.sha256=u.digest
             WHERE a.id IS NULL
             ORDER BY u.ord
             LIMIT 1",
        )
        .bind(project)
        .bind(note.task)
        .bind(&blocks)
        .bind(&attachments)
        .bind(&digests)
        .fetch_optional(&mut *db)
        .await?;
        if let Some(block) = invalid {
            return Err(Fault::Rule(
                "CONTENT_REFERENCE_UNAVAILABLE",
                json!({"path":"content.blocks","block_id":block}),
            ));
        }
    }
    note.details["content_schema_version"] = json!(1);
    note.details["content_digest"] = json!(envelope.digest);
    note.content_source = Some(content.to_owned());
    Ok(())
}

#[derive(Clone, Copy)]
struct Routing<'a> {
    protected: bool,
    bounded_reply: bool,
    tracked_reply: bool,
    reply: Option<&'a Original>,
}

async fn deliver(
    db: &mut PgConnection,
    work: &mut Write<'_>,
    input: &Send,
    mut note: Note<'_>,
    explicit: Option<&str>,
    state: Routing<'_>,
) -> Result<Value, Fault> {
    let Routing {
        bounded_reply,
        reply,
        ..
    } = state;
    validation::scope(db, work, input, &note, explicit, state).await?;
    if let Some(content) = input.content.as_ref() {
        validate_note_content(db, work.project, &mut note, content).await?;
    }
    let route = routing_phase::route(db, work, input, &mut note, explicit, state).await?;
    finalization::correction(db, work, input, &mut note).await?;
    finalization::permit_reply(work, input, explicit, &route, &mut note, bounded_reply)?;
    finalization::finish(
        db,
        work,
        note,
        route,
        finalization::FinishContext {
            bounded_reply: reply.filter(|_| bounded_reply),
            reply,
            explicit,
            reply_action: input.expected_reply_action.as_deref(),
        },
    )
    .await
}
