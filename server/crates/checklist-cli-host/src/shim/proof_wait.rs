//! Calls that wait for their conversation proof while other calls proceed (CL-820).
use super::{
    REPLY_MARGIN, StdioInput,
    pending_channel::{keep_request, notification},
};
use checklist_client::commands::mcp::{MAX_MCP_REQUEST_BYTES, take_proof_mark};
use serde_json::Value;
use std::{collections::VecDeque, future::pending, io, ops::ControlFlow, time::Duration};
use tokio::time::{Instant, sleep_until};

const RETRY: Duration = Duration::from_millis(100);
const AT_FULL_RATE: usize = 4;
const MAX_WAITING: usize = 64;
const MAX_WAITING_BYTES: usize = MAX_MCP_REQUEST_BYTES;
const PENDING: &str = "NO_SESSION_ID";
const UNSENT: [(&str, &str); 2] = [
    (
        "CHECKLIST_UNAVAILABLE",
        "its time ended, unless the line before says what failed",
    ),
    ("HOST_UNAVAILABLE", "the line before says what failed"),
];
pub type CallRefused = Box<dyn Fn(&'static str, Duration, &'static str) + Send + Sync>;
pub(super) fn to_stderr() -> CallRefused {
    Box::new(|code, waited, reason| {
        let ms = waited.as_millis();
        eprintln!("Checklist call refused code={code} waited_ms={ms} reason={reason}");
    })
}
pub(super) struct Request {
    pub(super) value: Result<Value, serde_json::Error>,
    pub(super) arrived: Instant,
    pub(super) bytes: usize,
    pub(super) refusal: Option<Value>,
}
struct Waiting {
    request: Request,
    again: Instant,
}
#[derive(Default)]
pub(super) struct ProofWait {
    calls: VecDeque<Waiting>,
    bytes: usize,
    took_turn: bool,
}
impl ProofWait {
    fn place(&self, bytes: usize, deadline: Instant) -> Result<Instant, &'static str> {
        if self.calls.len() >= MAX_WAITING || self.bytes + bytes > MAX_WAITING_BYTES {
            return Err("the channel has no room for one more call that waits for its proof");
        }
        let groups = u32::try_from(self.calls.len() / AT_FULL_RATE + 1).unwrap_or(u32::MAX);
        let again = Instant::now() + RETRY * groups;
        (again < deadline - REPLY_MARGIN)
            .then_some(again)
            .ok_or("no time was left for one more look for its proof")
    }
    fn keep(&mut self, mut request: Request, again: Instant, refusal: Option<Value>) {
        request.refusal = refusal;
        self.bytes += request.bytes;
        self.calls.push_back(Waiting { request, again });
    }
    pub(super) fn cancel(&mut self, id: &Value) {
        let bytes = &mut self.bytes;
        self.calls.retain(|c| keep_request(&c.request, id, bytes));
    }
    fn next_look(&self) -> Option<Instant> {
        self.calls.iter().map(|c| c.again).min()
    }
    fn take_due(&mut self) -> Option<Request> {
        let look = self.next_look().filter(|t| *t <= Instant::now())?;
        let first = self.calls.iter().position(|c| c.again == look)?;
        let call = self.calls.remove(first)?;
        self.bytes -= call.request.bytes;
        self.took_turn = true;
        Some(call.request)
    }
}
impl StdioInput {
    pub(super) fn hold(
        &mut self,
        req: Request,
        deadline: Instant,
        reply: &mut Option<Value>,
    ) -> bool {
        let Some(refusal) = reply else {
            return false;
        };
        if !take_proof_mark(refusal) {
            self.report_unsent(&req, refusal);
            return false;
        }
        match self.proofs.place(req.bytes, deadline) {
            Err(reason) => self.report(&req, PENDING, reason),
            Ok(again) => self.proofs.keep(req, again, reply.take()),
        }
        reply.is_none()
    }
    pub(super) fn waited_out(&self, req: &Request, deadline: Instant) -> Option<Value> {
        let refusal = req.refusal.as_ref()?;
        (Instant::now() >= deadline - REPLY_MARGIN).then(|| {
            self.report(req, PENDING, "its time ended while other calls ran");
            refusal.clone()
        })
    }
    fn report(&self, req: &Request, code: &'static str, reason: &'static str) {
        (self.refused)(code, req.arrived.elapsed(), reason);
    }
    fn report_unsent(&self, req: &Request, reply: &Value) {
        let res = &reply["result"];
        let code = &res["structuredContent"]["error"]["code"];
        let text = res["content"][0]["text"].as_str().unwrap_or("");
        let own = |o: &&(&str, &str)| *code == o.0 && text.starts_with(&format!("{}: ", o.0));
        if let Some((code, reason)) = UNSENT.iter().find(own) {
            self.report(req, code, reason);
        }
    }
    pub(super) async fn next(&mut self) -> io::Result<Option<Request>> {
        let mut step = self.step().await?;
        while step.is_continue() {
            step = self.step().await?;
        }
        Ok(step.break_value().flatten())
    }
    async fn step(&mut self) -> io::Result<ControlFlow<Option<Request>>> {
        if let Some(req) = self.take_ready() {
            return Ok(ControlFlow::Break(Some(req)));
        }
        let look = self.proofs.next_look();
        let read = tokio::select! {
            _read = self.read() => _read?,
            _look = until(look) => return Ok(ControlFlow::Continue(())),
        };
        let Some(req) = read else {
            return Ok(after_the_end(look).await);
        };
        if let Some(note) = notification(&req) {
            self.cancel_notification(note, None);
        }
        Ok(ControlFlow::Break(Some(req)))
    }
    fn take_ready(&mut self) -> Option<Request> {
        let queued = std::mem::take(&mut self.proofs.took_turn) && !self.queued.is_empty();
        let due = (!queued).then(|| self.proofs.take_due()).flatten();
        due.or_else(|| {
            let req = self.queued.pop_front()?;
            self.queued_bytes -= req.bytes;
            Some(req)
        })
    }
}
async fn after_the_end(look: Option<Instant>) -> ControlFlow<Option<Request>> {
    if look.is_none() {
        return ControlFlow::Break(None);
    }
    until(look).await;
    ControlFlow::Continue(())
}
async fn until(look: Option<Instant>) {
    match look {
        Some(look) => sleep_until(look).await,
        None => pending().await,
    }
}
#[cfg(test)]
#[path = "proof_wait_tests.rs"]
mod tests;
