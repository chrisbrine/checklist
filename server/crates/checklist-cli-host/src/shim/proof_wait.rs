//! Calls that wait for their conversation proof while the other calls go on (CL-820).
//!
//! Claude Code starts a tool as soon as its block of the message is complete, but writes the
//! line that proves the call only when the whole message is complete. Until then the broker
//! answers with a refusal that carries a mark. The front end keeps the call and asks again. The
//! last refusal of the broker has no mark. When the time of the call ends first, the client gets
//! the last marked refusal without its mark. For neither was anything sent to the server.
//!
//! The broker logs only its own refusals, so the front end reports the ones that it gives.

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

/// The code of each refusal with the mark.
const PENDING: &str = "NO_SESSION_ID";
/// The codes of a call that could not be sent for a reason of the channel, and what the log says.
const UNSENT: [(&str, &str); 2] = [
    (
        "CHECKLIST_UNAVAILABLE",
        "its time ended, unless the line before says what failed",
    ),
    ("HOST_UNAVAILABLE", "the line before says what failed"),
];

/// Report a refused call: its code, the time since it arrived, and the reason. Both texts are
/// fixed, because the text of a reply can come from a server.
pub type CallRefused = Box<dyn Fn(&'static str, Duration, &'static str)>;

/// The report of a front end without a host.
pub(super) fn to_stderr() -> CallRefused {
    Box::new(|code, waited, reason| {
        let waited = waited.as_millis();
        eprintln!("Checklist call refused code={code} waited_ms={waited} reason={reason}");
    })
}

/// One frame of the client, with the time at which it arrived.
pub(super) struct Request {
    pub(super) value: Result<Value, serde_json::Error>,
    pub(super) arrived: Instant,
    pub(super) bytes: usize,
    /// The refusal that a call gets when its time ends while it waits for its proof.
    pub(super) refusal: Option<Value>,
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
    /// The time of the next look for one more call, or why it cannot wait.
    fn place(&self, bytes: usize, deadline: Instant) -> Result<Instant, &'static str> {
        if self.calls.len() >= MAX_WAITING || self.bytes + bytes > MAX_WAITING_BYTES {
            return Err("the channel has no room for one more call that waits for its proof");
        }
        let groups = self.calls.len() / AT_FULL_RATE + 1;
        let again = Instant::now() + RETRY * u32::try_from(groups).unwrap_or(u32::MAX);
        (again < deadline - REPLY_MARGIN)
            .then_some(again)
            .ok_or("no time was left for one more look for its proof")
    }

    fn keep(&mut self, mut request: Request, again: Instant, refusal: Option<Value>) {
        request.refusal = refusal;
        self.bytes += request.bytes;
        self.calls.push_back(Waiting { request, again });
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
    /// Keep `request` when the mark of `reply` says that its proof may still come. The mark goes
    /// away in either case, so the client never sees it.
    pub(super) fn hold(
        &mut self,
        request: Request,
        deadline: Instant,
        reply: &mut Option<Value>,
    ) -> bool {
        let Some(refusal) = reply else { return false };
        if !take_proof_mark(refusal) {
            self.report_unsent(&request, refusal);
            return false;
        }
        match self.proofs.place(request.bytes, deadline) {
            Err(reason) => self.report(&request, PENDING, reason),
            Ok(again) => self.proofs.keep(request, again, reply.take()),
        }
        reply.is_none()
    }

    /// The refusal of a call that waited until `deadline`, for example behind a long call. It
    /// was never sent, so its outcome is known.
    pub(super) fn waited_out(&self, request: &Request, deadline: Instant) -> Option<Value> {
        let refusal = request.refusal.as_ref()?;
        (Instant::now() >= deadline - REPLY_MARGIN).then(|| {
            self.report(request, PENDING, "its time ended while other calls ran");
            refusal.clone()
        })
    }

    fn report(&self, request: &Request, code: &'static str, reason: &'static str) {
        (self.refused)(code, request.arrived.elapsed(), reason);
    }

    /// Report a call that the front end or the broker could not send for a reason of the channel.
    /// Their text starts with the code and a colon; other errors with the same code have no colon.
    fn report_unsent(&self, request: &Request, reply: &Value) {
        let result = &reply["result"];
        let code = &result["structuredContent"]["error"]["code"];
        let text = result["content"][0]["text"].as_str().unwrap_or("");
        let own = |own: &&(&str, &str)| *code == own.0 && text.starts_with(&format!("{}: ", own.0));
        if let Some((code, reason)) = UNSENT.iter().find(own) {
            self.report(request, code, reason);
        }
    }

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
