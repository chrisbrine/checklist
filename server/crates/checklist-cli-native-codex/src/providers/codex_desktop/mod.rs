//! Existing Mac desktop relays, driven only by a qualified machine broker.

pub mod policy;
mod shared_channel;
mod shared_control;
pub use shared_channel::serve_shared_channel;
pub use shared_control::{
    SharedCandidate, SharedControlInbox, SharedController, SharedRequest, SupervisorControl,
    SupervisorEvent, shared_control_loop, shared_controller,
};
#[cfg(test)]
mod proof_tests;

#[cfg(target_os = "macos")]
pub mod macos;

use checklist_cli_native_proof::desktop::{
    Dispatch, DispatchError, LeasedNote, Provider, Target, accepted, admit, before_deadline, claim,
    release, result,
};
use checklist_client::commands::Machine;
use policy::{
    ENABLED, HostIdentity, Inspection, OPEN_UNLOADED_THREADS, POLL_SECONDS, WAIT_SECONDS,
};
use serde_json::json;
use std::time::{Duration, Instant};
use uuid::Uuid;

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
    #[cfg(target_os = "macos")]
    Uncertain,
}

#[derive(Clone, Copy)]
pub enum OpenResult {
    #[cfg(target_os = "macos")]
    ExitedZero,
    #[cfg(target_os = "macos")]
    Failed,
    Refused,
    #[cfg(target_os = "macos")]
    OutcomeUnknown,
}

impl OpenResult {
    fn wire(self) -> &'static str {
        match self {
            #[cfg(target_os = "macos")]
            Self::ExitedZero => "exited_zero",
            #[cfg(target_os = "macos")]
            Self::Failed => "failed",
            Self::Refused => "refused",
            #[cfg(target_os = "macos")]
            Self::OutcomeUnknown => "outcome_unknown",
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub enum QueueItem {
    Pending,
    #[cfg(target_os = "macos")]
    Removed,
    #[cfg(target_os = "macos")]
    Locked,
    Unreadable,
}

/// Bind the post-wait load evidence to the same complete signed-host preflight.
pub struct OpenEvidence {
    pub(crate) inspection: Inspection,
    pub(crate) rollout_quiet_seconds: Option<i64>,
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

/// At most one queue call. Call once per target from a real dispatch pass.
/// All wait work belongs to that delivery and ends after four five-second polls.
pub async fn dispatch(
    machine: &Machine,
    target: &Target,
    host: &mut impl CodexHost,
) -> Result<Dispatch, DispatchError> {
    dispatch_hint(machine, target, host, None).await
}

pub async fn dispatch_hint(
    machine: &Machine,
    target: &Target,
    host: &mut impl CodexHost,
    message: Option<Uuid>,
) -> Result<Dispatch, DispatchError> {
    if target.provider != Provider::Codex || !ENABLED {
        return Ok(Dispatch::Pickup);
    }
    let Some(note) = claim(machine, target, message).await? else {
        return Ok(Dispatch::NoJob);
    };
    let content = note.content();
    let deadline = note.deadline(time::OffsetDateTime::now_utc());
    let first = inspect_host(host, target);
    let (Some(content), Some(deadline), Some(first)) = (content, deadline, first) else {
        release(machine, target, &note).await?;
        return Ok(Dispatch::Pickup);
    };
    let intent = admit(machine, target, &note).await?.intent;
    let last = inspect_host(host, target);
    let write = if last.as_ref() == Some(&first) && before_deadline(deadline) {
        host.queue(&first, target.conversation, &content)
    } else {
        QueueWrite::RefusedBeforeSpawn
    };
    let (outcome, evidence, item) = match write {
        QueueWrite::Accepted(item) => (
            Dispatch::Accepted,
            json!({"kind":"provider_accepted","item_id":item}),
            item,
        ),
        QueueWrite::RefusedBeforeSpawn => (Dispatch::Pickup, json!({"kind":"refused"}), None),
        #[cfg(target_os = "macos")]
        QueueWrite::Uncertain => (Dispatch::Uncertain, json!({"kind":"uncertain"}), None),
    };
    result(machine, target, &note, intent, evidence).await?;
    if let Some(item) = item {
        let accepted = AcceptedItem {
            id: &item,
            intent,
            host: &first,
        };
        followup(machine, target, host, &note, accepted, deadline).await?;
    }
    Ok(outcome)
}

fn inspect_host(host: &mut impl CodexHost, target: &Target) -> Option<HostIdentity> {
    let inspection = host.inspect(target)?;
    policy::preflight(ENABLED, target.conversation, &inspection)
        .ok()
        .cloned()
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
    let may_open = poll_item(machine, target, host, note, &accepted_item, lease_deadline).await?;
    if OPEN_UNLOADED_THREADS
        && may_open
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

async fn poll_item(
    machine: &Machine,
    target: &Target,
    host: &mut impl CodexHost,
    note: &LeasedNote,
    accepted: &AcceptedItem<'_>,
    lease_deadline: Instant,
) -> Result<bool, DispatchError> {
    let AcceptedItem {
        id: item, intent, ..
    } = accepted;
    let start = tokio::time::Instant::now();
    let mut exec_seen = false;
    for second in (0..=WAIT_SECONDS).step_by(POLL_SECONDS as usize) {
        tokio::time::sleep_until(start + Duration::from_secs(second)).await;
        if !before_deadline(lease_deadline) {
            return Ok(false);
        }
        if let Some(evidence) = host.open_evidence(target) {
            exec_seen |=
                policy::exec_observed(target.conversation, &evidence.inspection.after_queue_read);
        }
        let queue = match host.item(target, item) {
            #[cfg(target_os = "macos")]
            QueueItem::Removed => Some(if exec_seen {
                "removed_with_exec"
            } else {
                "removed"
            }),
            QueueItem::Unreadable => Some("unreadable"),
            #[cfg(target_os = "macos")]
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
            return Ok(queue == "pending" && !exec_seen);
        }
    }
    Ok(!exec_seen)
}
