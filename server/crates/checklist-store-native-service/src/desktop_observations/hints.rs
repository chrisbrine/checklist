mod inactive;
use checklist_domain::communication::container_relay::{WakeContext, WakeContextRaw};
use checklist_store_core::Error;
use checklist_store_routing::routing::{ReplyGrant, check_delivery_recipient};
pub use inactive::{HintFor, hint_target, inactive_hint};
use sqlx::PgConnection;

const PAGE_SIZE: i64 = 1;

pub struct DeliveryHint {
    pub recipient_session_id: String,
    pub message_id: String,
    pub authority: HintAuthority,
    wake: Option<serde_json::Value>,
    wake_context: Option<WakeContext>,
}

impl DeliveryHint {
    pub fn payload(&self) -> serde_json::Value {
        self.payload_for(false)
    }

    pub fn payload_with_context(&self) -> serde_json::Value {
        self.payload_for(true)
    }

    fn payload_for(&self, include_context: bool) -> serde_json::Value {
        let mut payload = serde_json::json!({
            "recipient_session_id": self.recipient_session_id,
            "message_id": self.message_id,
        });
        if let Some(wake) = &self.wake {
            let mut wake = wake.clone();
            let context = include_context.then_some(self.wake_context.as_ref()).flatten();
            attach_context(&mut wake, context);
            payload["wake"] = wake;
        }
        payload
    }
}

fn attach_context(wake: &mut serde_json::Value, context: Option<&WakeContext>) {
    let Some(context) = context else { return };
    let Some(object) = wake.as_object_mut() else {
        return;
    };
    if let Ok(value) = serde_json::to_value(context) {
        object.insert("context".into(), value);
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct HintAuthority {
    project: String,
    session: String,
    generation: i64,
    grant: ReplyGrant,
}

impl HintAuthority {
    pub async fn current(&self, db: &mut PgConnection) -> Result<bool, Error> {
        check_delivery_recipient(
            db,
            &self.project,
            &self.session,
            self.generation,
            self.grant,
        )
        .await
    }
}

pub struct HintPage {
    pub checkpoint: i64,
    pub hints: Vec<(i64, DeliveryHint)>,
    pub more: bool,
}

#[derive(sqlx::FromRow)]
struct HintRow {
    seq: i64,
    recipient_session_id: String,
    message_id: String,
    project: String,
    generation: i64,
    grant: Option<serde_json::Value>,
    wake: Option<serde_json::Value>,
    wake_context: Option<serde_json::Value>,
}

/// Use the same post-commit event order as the application activity stream.
/// A new machine connection starts at the head. Material that predates it stays
/// available in the authenticated inbox.
pub async fn hint_page(
    db: &mut PgConnection,
    (issuer, generation): (&str, i64),
    after: Option<i64>,
) -> Result<HintPage, Error> {
    let head = sqlx::query_scalar::<_, i64>("SELECT event_head FROM checklist.installation")
        .fetch_one(&mut *db)
        .await?;
    let mut result = HintPage {
        checkpoint: head,
        hints: Vec::new(),
        more: false,
    };
    let Some(after) = after else {
        return Ok(result);
    };
    if after > head {
        return Err(Error::Conflict);
    }
    let rows: Vec<HintRow> = sqlx::query_as(include_str!("hints.sql"))
        .bind(issuer)
        .bind(generation)
        .bind(after)
        .bind(head)
        .bind(PAGE_SIZE)
        .fetch_all(&mut *db)
        .await?;
    if rows.len() == PAGE_SIZE as usize {
        result.checkpoint = rows.last().expect("nonempty page").seq;
        result.more = result.checkpoint < head;
    }
    if let Some(row) = rows.into_iter().next()
        && let Some(authority) = row.authority()
        && authority.current(db).await?
    {
        let wake_context = row
            .wake_context
            .and_then(|value| serde_json::from_value::<WakeContextRaw>(value).ok())
            .map(WakeContextRaw::into_context);
        result.hints.push((
            row.seq,
            DeliveryHint {
                recipient_session_id: row.recipient_session_id,
                message_id: row.message_id,
                authority,
                wake: row.wake,
                wake_context,
            },
        ));
    }
    Ok(result)
}

impl HintRow {
    fn authority(&self) -> Option<HintAuthority> {
        Some(HintAuthority {
            project: self.project.clone(),
            session: self.recipient_session_id.clone(),
            generation: self.generation,
            grant: serde_json::from_value(self.grant.clone()?).ok()?,
        })
    }
}
