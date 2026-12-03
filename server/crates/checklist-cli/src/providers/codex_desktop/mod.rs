//! Existing Mac desktop relays, driven only by a qualified machine broker.

pub mod lifecycle;
pub mod policy;

#[path = "../claude_desktop/mod.rs"]
pub mod claude;

#[cfg(target_os = "macos")]
pub mod macos;

use checklist_client::commands::{Error as ClientError, Machine};
use policy::{
    ENABLED, HostIdentity, Inspection, OPEN_UNLOADED_THREADS, POLL_SECONDS, WAIT_SECONDS,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use uuid::Uuid;

const MAX_CONTENT: usize = 128 * 1024;

#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Provider {
    Codex,
    Claude,
}

#[derive(Clone, Eq, PartialEq)]
pub struct Target {
    pub project_id: String,
    pub session_id: String,
    pub recipient_generation: i64,
    pub installation: String,
    pub conversation: Uuid,
    pub provider: Provider,
}

impl Target {
    pub(crate) fn wire(&self) -> Value {
        json!({
            "project_id":self.project_id,"session_id":self.session_id,
            "recipient_generation":self.recipient_generation,"installation":self.installation,
            "conversation":self.conversation,
            "provider":match self.provider { Provider::Codex => "codex", Provider::Claude => "claude" },
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LeasedNote {
    delivery_id: Uuid,
    message_id: Uuid,
    created_at: String,
    author: String,
    origin: String,
    body: String,
    reply_allowed: bool,
    lease: Uuid,
    lease_until: String,
}

impl LeasedNote {
    fn content(&self) -> Option<String> {
        if self.body.trim().is_empty() || self.body.contains('\0') {
            return None;
        }
        let content = format!(
            "Checklist note {} from {} ({}), originally sent {}.\n{}",
            self.message_id, self.author, self.origin, self.created_at, self.body
        );
        (content.len() <= MAX_CONTENT && !content.contains('\0')).then_some(content)
    }

    fn deadline(&self, now: time::OffsetDateTime) -> Option<Instant> {
        let end = time::OffsetDateTime::parse(
            &self.lease_until,
            &time::format_description::well_known::Rfc3339,
        )
        .ok()?;
        let duration = Duration::try_from(end - now).ok()?;
        Instant::now().checked_add(duration.min(Duration::from_secs(30)))
    }
}

#[derive(Debug)]
pub enum DispatchError {
    Client(ClientError),
    InvalidReceipt,
}

impl From<ClientError> for DispatchError {
    fn from(value: ClientError) -> Self {
        Self::Client(value)
    }
}

/// The Mac supervisor observes the exact enrolled host and owns the local
/// signing, process and provider database boundary. Only it uses this adapter.
pub trait CodexHost {
    fn inspect(&mut self, target: &Target) -> Option<Inspection>;
    fn queue(
        &mut self,
        host: &policy::HostIdentity,
        conversation: Uuid,
        content: &str,
    ) -> QueueWrite;
    fn item(&mut self, target: &Target, item_id: &str) -> QueueItem;
    fn open_evidence(&mut self, target: &Target) -> Option<OpenEvidence>;
    fn open(&mut self, host: &policy::HostIdentity, conversation: Uuid) -> OpenResult;
}

pub enum QueueWrite {
    Accepted(Option<String>),
    RefusedBeforeSpawn,
    Uncertain,
}

#[derive(Clone, Copy)]
pub enum OpenResult {
    ExitedZero,
    Failed,
    Refused,
    OutcomeUnknown,
}

impl OpenResult {
    fn wire(self) -> &'static str {
        match self {
            Self::ExitedZero => "exited_zero",
            Self::Failed => "failed",
            Self::Refused => "refused",
            Self::OutcomeUnknown => "outcome_unknown",
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub enum QueueItem {
    Pending,
    Removed,
    Locked,
    Unreadable,
}

/// Bind the post-wait load evidence to the same complete signed-host preflight.
pub struct OpenEvidence {
    pub inspection: Inspection,
    pub rollout_quiet_seconds: Option<i64>,
}

impl OpenEvidence {
    fn may_open(&self, thread: Uuid, accepted_host: &HostIdentity) -> bool {
        policy::may_open(
            thread,
            &self.inspection,
            accepted_host,
            self.rollout_quiet_seconds,
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Dispatch {
    NoJob,
    Pickup,
    Accepted,
    TransportWritten,
    Uncertain,
}

/// At most one queue call. Call once per target from a real dispatch pass.
/// All wait work belongs to that delivery and ends after four five-second polls.
pub async fn dispatch(
    machine: &Machine,
    target: &Target,
    host: &mut impl CodexHost,
) -> Result<Dispatch, DispatchError> {
    if target.provider != Provider::Codex || !ENABLED {
        return Ok(Dispatch::Pickup);
    }
    let Some(note) = claim(machine, target).await? else {
        return Ok(Dispatch::NoJob);
    };
    let content = note.content();
    let deadline = note.deadline(time::OffsetDateTime::now_utc());
    let first = host.inspect(target).and_then(|i| {
        policy::preflight(ENABLED, target.conversation, &i)
            .ok()
            .cloned()
    });
    let (Some(content), Some(deadline), Some(first)) = (content, deadline, first) else {
        release(machine, target, &note).await?;
        return Ok(Dispatch::Pickup);
    };
    let intent = admit(machine, target, &note).await?.intent;
    let last = host.inspect(target).and_then(|i| {
        policy::preflight(ENABLED, target.conversation, &i)
            .ok()
            .cloned()
    });
    let write = if last.as_ref() == Some(&first) && before_deadline(deadline) {
        host.queue(&first, target.conversation, &content)
    } else {
        QueueWrite::RefusedBeforeSpawn
    };
    match write {
        QueueWrite::Accepted(item) => {
            result(
                machine,
                target,
                &note,
                intent,
                json!({"kind":"provider_accepted","item_id":item}),
            )
            .await?;
            if let Some(item) = item {
                followup(
                    machine,
                    target,
                    host,
                    &note,
                    AcceptedItem {
                        id: &item,
                        intent,
                        host: &first,
                    },
                    deadline,
                )
                .await?;
            }
            Ok(Dispatch::Accepted)
        }
        QueueWrite::RefusedBeforeSpawn => {
            result(machine, target, &note, intent, json!({"kind":"refused"})).await?;
            Ok(Dispatch::Pickup)
        }
        QueueWrite::Uncertain => {
            result(machine, target, &note, intent, json!({"kind":"uncertain"})).await?;
            Ok(Dispatch::Uncertain)
        }
    }
}

struct AcceptedItem<'a> {
    id: &'a str,
    intent: Uuid,
    host: &'a HostIdentity,
}

async fn followup(
    machine: &Machine,
    target: &Target,
    host: &mut impl CodexHost,
    note: &LeasedNote,
    accepted_item: AcceptedItem<'_>,
    lease_deadline: Instant,
) -> Result<(), DispatchError> {
    let AcceptedItem {
        id: item,
        intent,
        host: accepted_host,
    } = accepted_item;
    let start = tokio::time::Instant::now();
    let mut exec_seen = false;
    for second in (0..=WAIT_SECONDS).step_by(POLL_SECONDS as usize) {
        tokio::time::sleep_until(start + Duration::from_secs(second)).await;
        if !before_deadline(lease_deadline) {
            return Ok(());
        }
        if let Some(evidence) = host.open_evidence(target) {
            exec_seen |=
                policy::exec_observed(target.conversation, &evidence.inspection.after_queue_read);
        }
        let queue = match host.item(target, item) {
            QueueItem::Removed => Some(if exec_seen {
                "removed_with_exec"
            } else {
                "removed"
            }),
            QueueItem::Unreadable => Some("unreadable"),
            QueueItem::Locked if second == WAIT_SECONDS => Some("unreadable"),
            QueueItem::Pending if second == WAIT_SECONDS => Some("pending"),
            _ => None,
        };
        if let Some(queue) = queue {
            machine
                .observations(json!({"target":target.wire(),"observation":{
                    "kind":"codex_queue","delivery_id":note.delivery_id,"intent":intent,
                    "item_id":item,"queue":queue,
                }}))
                .await?;
            if queue != "pending" {
                return Ok(());
            }
            break;
        }
    }
    if OPEN_UNLOADED_THREADS
        && !exec_seen
        && before_deadline(lease_deadline)
        && let Some(first) = host.open_evidence(target)
        && first.may_open(target.conversation, accepted_host)
        && host.item(target, item) == QueueItem::Pending
    {
        let reply = machine.observations(json!({"target":target.wire(),"observation":{
            "kind":"codex_reserve_open","delivery_id":note.delivery_id,"intent":intent,"item_id":item,
        }})).await?;
        if reply["data"]["admitted"] == true
            && before_deadline(lease_deadline)
            && host.item(target, item) == QueueItem::Pending
            && let Some(last) = host.open_evidence(target)
            && last.may_open(target.conversation, accepted_host)
        {
            let outcome = host.open(accepted_host, target.conversation);
            let response = machine
                .observations(json!({"target":target.wire(),"observation":{
                    "kind":"codex_open_result","delivery_id":note.delivery_id,"intent":intent,
                    "item_id":item,"outcome":outcome.wire(),
                }}))
                .await?;
            accepted(&response, "recorded")?;
        }
    }
    Ok(())
}

fn before_deadline(deadline: Instant) -> bool {
    Instant::now() < deadline
}

async fn claim(machine: &Machine, target: &Target) -> Result<Option<LeasedNote>, DispatchError> {
    let value = machine
        .lease(json!({"target":target.wire(),"lease":{"action":"claim"}}))
        .await?;
    serde_json::from_value(
        value
            .get("data")
            .ok_or(DispatchError::InvalidReceipt)?
            .clone(),
    )
    .map_err(|_| DispatchError::InvalidReceipt)
}

async fn release(
    machine: &Machine,
    target: &Target,
    note: &LeasedNote,
) -> Result<(), DispatchError> {
    let response = machine
        .lease(json!({"target":target.wire(),"lease":{
            "action":"release","delivery_id":note.delivery_id,"lease":note.lease,
        }}))
        .await?;
    accepted(&response, "released")
}

#[derive(Deserialize)]
struct Admission {
    intent: Uuid,
    #[serde(default)]
    reply_allowed: bool,
}

async fn admit(
    machine: &Machine,
    target: &Target,
    note: &LeasedNote,
) -> Result<Admission, DispatchError> {
    let response = machine
        .lease(json!({"target":target.wire(),"lease":{
            "action":"admit","delivery_id":note.delivery_id,"lease":note.lease,
        }}))
        .await?;
    serde_json::from_value(response["data"].clone()).map_err(|_| DispatchError::InvalidReceipt)
}

async fn result(
    machine: &Machine,
    target: &Target,
    note: &LeasedNote,
    intent: Uuid,
    result: Value,
) -> Result<(), DispatchError> {
    result_for(
        machine,
        target,
        note.delivery_id,
        note.lease,
        intent,
        result,
    )
    .await
}

async fn result_for(
    machine: &Machine,
    target: &Target,
    delivery: Uuid,
    lease: Uuid,
    intent: Uuid,
    result: Value,
) -> Result<(), DispatchError> {
    let response = machine
        .delivery_result(
            &delivery.to_string(),
            json!({"target":target.wire(),"effect":{
                "lease":lease,"intent":intent,"result":result,
            }}),
        )
        .await?;
    accepted(&response, "recorded")
}

fn accepted(response: &Value, field: &str) -> Result<(), DispatchError> {
    if response["data"][field] == true {
        Ok(())
    } else {
        Err(DispatchError::InvalidReceipt)
    }
}
