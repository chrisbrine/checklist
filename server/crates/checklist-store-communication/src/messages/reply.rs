use super::*;

#[derive(sqlx::FromRow)]
pub(super) struct Original {
    pub(super) id: String,
    pub(super) revision: i64,
    pub(super) task: Option<String>,
    pub(super) triage: Option<String>,
    pub(super) epic: Option<String>,
    pub(super) conversation: Option<String>,
    pub(super) author: String,
    pub(super) author_kind: String,
    pub(super) origin: String,
    pub(super) direction: bool,
    pub(super) details: Value,
}

pub(super) async fn lock_original(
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

pub(crate) async fn ordinary_reply_scope(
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

pub(super) async fn reply_route(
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
        verify_reply_member(db, work.project, conversation, session, &generation).await?;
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

async fn verify_reply_member(
    db: &mut PgConnection,
    project: &str,
    conversation: &str,
    session: &str,
    generation: &str,
) -> Result<(), Fault> {
    let valid: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM checklist.conversation_participants cp
              WHERE cp.project_id=$1 AND cp.conversation_id=$2 AND cp.session_id=$3 AND cp.generation::text=$4)",
        ).bind(project).bind(conversation).bind(session).bind(generation).fetch_one(&mut *db).await?;
    if !valid {
        return Err(Fault::code("FORBIDDEN"));
    }
    Ok(())
}
