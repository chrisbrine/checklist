//! Calls that wait for their conversation proof while the other calls go on (CL-820).
//!
//! Claude Code starts a tool as soon as its block of the message is complete, but writes the
//! line that proves the call only when the whole message is complete. Until then the broker
//! answers with a refusal that carries a mark. The front end keeps the call and asks again. The
//! last refusal of the broker has no mark. When the time of the call ends first, the client gets
//! the last marked refusal without its mark. For neither was anything sent to the server.

use super::{
    REPLY_MARGIN, StdioInput,
    pending_channel::{keep_request, notification},
};
use checklist_client::commands::mcp::{MAX_MCP_REQUEST_BYTES, take_proof_mark};
use serde_json::Value;
use std::{collections::VecDeque, future::pending, io, ops::ControlFlow, time::Duration};
use tokio::time::{Instant, sleep_until};

/// The time between two looks for the proof of one call.
const RETRY: Duration = Duration::from_millis(100);
/// Each group of this many calls that already waits adds one more `RETRY`, so a channel makes at
/// most about 40 looks in a second.
const AT_FULL_RATE: usize = 4;
/// The most calls that wait at once, and the most bytes they hold: one request of the largest
/// size. The next call gets its refusal without a wait.
const MAX_WAITING: usize = 64;
const MAX_WAITING_BYTES: usize = MAX_MCP_REQUEST_BYTES;

/// One frame of the client, with the time by which it needs its reply.
pub(super) struct Request {
    pub(super) value: Result<Value, serde_json::Error>,
    pub(super) deadline: Instant,
    pub(super) bytes: usize,
    /// The refusal that a call gets when its time ends while it waits for its proof.
    pub(super) refusal: Option<Value>,
}

impl Request {
    /// The refusal of a call that waited until `deadline`, for example behind a long call. It
    /// was never sent, so its outcome is known.
    pub(super) fn waited_out(&self, deadline: Instant) -> Option<Value> {
        let refusal = self.refusal.as_ref()?;
        (Instant::now() >= deadline - REPLY_MARGIN).then(|| {
            eprintln!("Checklist call got no conversation proof before its time ended");
            refusal.clone()
        })
    }
}

struct Waiting {
    request: Request,
    again: Instant,
}

/// The calls that wait.
#[derive(Default)]
pub(super) struct ProofWait {
    calls: VecDeque<Waiting>,
    bytes: usize,
    /// The last request came from `calls`, so a queued one is next.
    took_turn: bool,
}

impl ProofWait {
    /// Keep `request` when the mark of `reply` says that its proof may still come. The mark
    /// goes away in either case, so the client never sees it.
    pub(super) fn hold(
        &mut self,
        mut request: Request,
        deadline: Instant,
        reply: &mut Option<Value>,
    ) -> bool {
        if !reply.as_mut().is_some_and(take_proof_mark) {
            return false;
        }
        let groups = self.calls.len() / AT_FULL_RATE + 1;
        let again = Instant::now() + RETRY * u32::try_from(groups).unwrap_or(u32::MAX);
        let room =
            self.calls.len() < MAX_WAITING && self.bytes + request.bytes <= MAX_WAITING_BYTES;
        if !room || again >= deadline - REPLY_MARGIN {
            return false;
        }
        request.refusal = reply.take();
        self.bytes += request.bytes;
        self.calls.push_back(Waiting { request, again });
        true
    }

    /// The client cancelled `id`, so it gets no reply.
    pub(super) fn cancel(&mut self, id: &Value) {
        let bytes = &mut self.bytes;
        self.calls
            .retain(|call| keep_request(&call.request, id, bytes));
    }

    fn next_look(&self) -> Option<Instant> {
        self.calls.iter().map(|call| call.again).min()
    }

    fn take_due(&mut self) -> Option<Request> {
        let look = self.next_look().filter(|look| *look <= Instant::now())?;
        let first = self.calls.iter().position(|call| call.again == look)?;
        let call = self.calls.remove(first)?;
        self.bytes -= call.request.bytes;
        self.took_turn = true;
        Some(call.request)
    }
}

impl StdioInput {
    /// The next request to serve. A call that waits for its proof and a queued call take turns,
    /// so neither kind holds up the other. After the end of the input, the calls that wait still
    /// get their replies.
    pub(super) async fn next(&mut self) -> io::Result<Option<Request>> {
        let mut step = self.step().await?;
        while step.is_continue() {
            step = self.step().await?;
        }
        Ok(step.break_value().flatten())
    }

    /// One request, the end, or no result yet because a call became due for its next look.
    async fn step(&mut self) -> io::Result<ControlFlow<Option<Request>>> {
        if let Some(request) = self.take_ready() {
            return Ok(ControlFlow::Break(Some(request)));
        }
        let look = self.proofs.next_look();
        let read = tokio::select! {
            _read = self.read() => _read?,
            _look = until(look) => return Ok(ControlFlow::Continue(())),
        };
        let Some(request) = read else {
            return Ok(after_the_end(look).await);
        };
        if let Some(notification) = notification(&request) {
            self.cancel_notification(notification, None);
        }
        Ok(ControlFlow::Break(Some(request)))
    }

    fn take_ready(&mut self) -> Option<Request> {
        let queued_is_next = std::mem::take(&mut self.proofs.took_turn) && !self.queued.is_empty();
        let due = (!queued_is_next).then(|| self.proofs.take_due()).flatten();
        due.or_else(|| {
            let request = self.queued.pop_front()?;
            self.queued_bytes -= request.bytes;
            Some(request)
        })
    }
}

/// The input ended. A call that waits still gets its next look.
async fn after_the_end(look: Option<Instant>) -> ControlFlow<Option<Request>> {
    if look.is_none() {
        return ControlFlow::Break(None);
    }
    until(look).await;
    ControlFlow::Continue(())
}

/// Wait until `look`, or for ever without one.
async fn until(look: Option<Instant>) {
    match look {
        Some(look) => sleep_until(look).await,
        None => pending().await,
    }
}

#[cfg(test)]
#[path = "proof_wait_tests.rs"]
mod tests;
