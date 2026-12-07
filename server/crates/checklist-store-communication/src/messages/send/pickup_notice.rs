use super::*;
use serde::Serialize;

pub(super) struct Notice {
    sender: routing::Target,
    recipient: String,
    reason: Reason,
}

enum Reason {
    NotConnected,
    RouteRefused,
}

impl Reason {
    fn description(&self) -> (&'static str, &'static str) {
        match self {
            Self::NotConnected => ("not_connected", "has no enrolled live delivery route"),
            Self::RouteRefused => (
                "route_refused",
                "had its native delivery route refuse the message",
            ),
        }
    }
}

pub(super) async fn prepare(
    db: &mut PgConnection,
    work: &Write<'_>,
    recipient: Option<&routing::Target>,
) -> Result<Option<Notice>, Fault> {
    let (Some(recipient), Ok((sender, generation)), Some(grant)) =
        (recipient, work.actor.worker(), work.actor.grant)
    else {
        return Ok(None);
    };
    if !pickup_only(db, recipient).await? {
        return Ok(None);
    }
    Ok(sender_inbox(db, work.project, sender, grant)
        .await?
        .filter(|inbox| inbox.generation == generation && inbox.grant() == grant)
        .map(|inbox| Notice {
            sender: inbox.target("recipient", None),
            recipient: recipient.session.clone(),
            reason: Reason::NotConnected,
        }))
}

async fn sender_inbox(
    db: &mut PgConnection,
    project: &str,
    sender: &str,
    grant: routing::ReplyGrant,
) -> Result<Option<routing::LiveSession>, Fault> {
    if grant.designation.is_some() {
        routing::designated_recipient(db, sender).await
    } else {
        routing::live_session(db, project, sender, Some("session_inbox")).await
    }
}

#[derive(Deserialize, Serialize)]
struct SenderFence {
    generation: i64,
    grant: routing::ReplyGrant,
}

pub(super) async fn save_sender_fence(
    db: &mut PgConnection,
    work: &Write<'_>,
    message: &str,
) -> Result<(), Error> {
    let (Ok((_, generation)), Some(grant)) = (work.actor.worker(), work.actor.grant) else {
        return Ok(());
    };
    // Delivery details have an allowlisted public projection. The original
    // message already owns the sender identity.
    sqlx::query(
        "UPDATE checklist.deliveries SET details=details || jsonb_build_object('native_sender', $3::jsonb)
         WHERE project_id=$1 AND message_id=$2",
    )
    .bind(work.project)
    .bind(message)
    .bind(sqlx::types::Json(SenderFence { generation, grant }))
    .execute(db)
    .await?;
    Ok(())
}

/// The private disposition stored with a definitive native relay result.
#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NativeRefusalNotice {
    Queued,
    AlreadyQueued,
    SenderAuthorityChanged,
    SenderInboxUnavailable,
    MissingSenderFence,
    IneligibleMessage,
}

#[derive(sqlx::FromRow)]
struct RefusedDelivery {
    message: String,
    recipient: String,
    sender: Option<String>,
    sender_fence: Option<Value>,
    notice_queued: bool,
}

/// Run inside the admitted native result transaction under the project work
/// fence, which serializes refusal notices across copies of the same message.
pub async fn native_refusal_notice(
    db: &mut PgConnection,
    project: &str,
    delivery: &str,
) -> Result<TransactionWork<NativeRefusalNotice>, Error> {
    let original: RefusedDelivery = sqlx::query_as(
        "SELECT d.message_id::text AS message, d.recipient_session_id::text AS recipient,
            CASE WHEN m.origin='agent' THEN m.author_session_id::text END AS sender,
            d.details->'native_sender' AS sender_fence,
            EXISTS (SELECT 1 FROM checklist.deliveries prior
                WHERE prior.project_id=d.project_id AND prior.message_id=d.message_id
                  AND prior.details->>'native_sender_notice'='queued') AS notice_queued
         FROM checklist.deliveries d
         LEFT JOIN checklist.messages m ON m.project_id=d.project_id AND m.id=d.message_id
         WHERE d.project_id=$1 AND d.id=$2",
    )
    .bind(project)
    .bind(delivery)
    .fetch_one(&mut *db)
    .await?;
    let mut work = Write {
        project,
        actor: Actor::system(),
        events: Vec::new(),
    };
    let disposition = original
        .notify(db, &mut work)
        .await
        .map_err(|error| match error {
            Fault::Store(error) => error,
            Fault::Rule(..) => Error::Conflict,
        })?;
    Ok(work.done(disposition))
}

impl RefusedDelivery {
    async fn notify(
        self,
        db: &mut PgConnection,
        work: &mut Write<'_>,
    ) -> Result<NativeRefusalNotice, Fault> {
        let Some(sender) = self.sender else {
            return Ok(NativeRefusalNotice::IneligibleMessage);
        };
        let Some(fence) = self
            .sender_fence
            .and_then(|value| serde_json::from_value::<SenderFence>(value).ok())
        else {
            return Ok(NativeRefusalNotice::MissingSenderFence);
        };
        if self.notice_queued {
            return Ok(NativeRefusalNotice::AlreadyQueued);
        }
        let Some(inbox) = sender_inbox(db, work.project, &sender, fence.grant).await? else {
            return Ok(NativeRefusalNotice::SenderInboxUnavailable);
        };
        if inbox.generation != fence.generation || inbox.grant() != fence.grant {
            return Ok(NativeRefusalNotice::SenderAuthorityChanged);
        }
        Notice {
            sender: inbox.target("recipient", None),
            recipient: self.recipient,
            reason: Reason::RouteRefused,
        }
        .save(db, work, &self.message)
        .await?;
        Ok(NativeRefusalNotice::Queued)
    }
}

async fn pickup_only(db: &mut PgConnection, recipient: &routing::Target) -> Result<bool, Fault> {
    // An enrolled desktop route makes its own liveness decision. Other
    // bindings can pull the inbox, but provide no native route to the thread.
    let pickup_only = sqlx::query_scalar(
        "SELECT s.parent_session_id IS NOT NULL OR s.native_subagent_id IS NOT NULL
             OR (s.provider,b.attestation->>'binding_scope') NOT IN
                (('codex','codex_desktop'),('claude','claude_desktop'))
         FROM checklist.sessions s JOIN checklist.identity_broker_sessions b ON b.session_id=s.id
         WHERE s.id=$1 AND s.authorization_generation=$2",
    )
    .bind(&recipient.session)
    .bind(recipient.generation)
    .fetch_optional(db)
    .await?
    .flatten()
    .unwrap_or(false);
    Ok(pickup_only)
}

impl Notice {
    pub(super) async fn save(
        self,
        db: &mut PgConnection,
        work: &mut Write<'_>,
        message: &str,
    ) -> Result<(), Fault> {
        let (reason, description) = self.reason.description();
        let body = format!(
            "Checklist saved message {message} for pickup. Session {} {description}. The message was not delivered through a live route.",
            self.recipient
        );
        let mut write = Write {
            project: work.project,
            actor: Actor::system(),
            events: Vec::new(),
        };
        let note = Note {
            body: &body,
            task: None,
            triage: None,
            epic: None,
            kind: "note",
            audience: None,
            direction: false,
            reply_to: None,
            conversation: None,
            details: json!({"delivery_notice":{
                "message_id": message,
                "recipient_session_id": self.recipient,
                "reason": reason,
                "delivery_status": "saved_for_pickup"
            }}),
            content_source: None,
        };
        let sender = self.sender.session.clone();
        let mut route = routing::Route::default();
        route.add(self.sender);
        append(db, &mut write, note, route).await?;
        for mut event in write.events {
            event.visibility = "session".into();
            event.visibility_key = Some(sender.clone());
            work.events.push(event);
        }
        Ok(())
    }
}
