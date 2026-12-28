mod inactive;
use checklist_domain::communication::{
    container_relay::{WakeContext, WakeContextRaw},
    expected_response::session_owes_reply,
};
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
            let context = include_context
                .then_some(self.wake_context.as_ref())
                .flatten();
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
        let mut wake_context = row
            .wake_context
            .as_ref()
            .and_then(|value| serde_json::from_value::<WakeContextRaw>(value.clone()).ok())
            .map(WakeContextRaw::into_context);
        if let Some(ctx) = wake_context.as_mut() {
            enrich_wake_context(db, &row, ctx).await?;
        }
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

async fn enrich_wake_context(
    db: &mut PgConnection,
    row: &HintRow,
    ctx: &mut WakeContext,
) -> Result<(), Error> {
    ctx.project_id = Some(row.project.clone());
    ctx.message_id = Some(row.message_id.clone());
    ctx.delivery_id = row
        .wake
        .as_ref()
        .and_then(|w| w["delivery_id"].as_str())
        .map(str::to_owned);
    type WakeMetaRow = (Option<String>, Option<String>, Option<serde_json::Value>);
    let meta: Option<WakeMetaRow> = sqlx::query_as(
        "SELECT m.details->>'purpose', m.details->>'action_requested',
                    m.details->'expected_response'
             FROM checklist.messages m
             WHERE m.project_id=$1 AND m.id=$2",
    )
    .bind(&row.project)
    .bind(&row.message_id)
    .fetch_optional(&mut *db)
    .await?;
    if let Some((purpose, action_requested, expected_response)) = meta {
        let roles = checklist_store_routing::routing::ReplyRoles::load(
            db,
            &row.recipient_session_id,
            row.generation,
            expected_response
                .iter()
                .map(|exp| (row.project.as_str(), row.message_id.as_str(), exp)),
        )
        .await?;
        let role = roles.get(&row.project, &row.message_id);
        ctx.purpose = purpose;
        ctx.action_requested = action_requested;
        ctx.expects_reply = expected_response
            .as_ref()
            .is_some_and(|exp| session_owes_reply(exp, &row.recipient_session_id, role.as_slice()));
    }
    *ctx = ctx.sanitized();
    Ok(())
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
