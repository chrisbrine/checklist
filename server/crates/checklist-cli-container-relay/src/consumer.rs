//! The hint consumer of one container issuer.

mod renewal;
pub(crate) use renewal::{Connected, Opened};
pub use renewal::{HintMachine, hint_renewal_window};
use renewal::{MIN_RENEW_AGE, NextFrame, next_or_renew, rotated_disconnect};

use crate::{
    hint::{DeliveryHint, DeliveryHints, HintFrame},
    registry::{Registry, Serving},
    t3::{self, Outcome, ProcessProbe},
};
use checklist_client::commands::{Error, Machine};
use serde_json::{Value, json};
use std::{fmt, io, time::Duration};
use tokio::time::Instant;
use uuid::Uuid;

/// The first pause before a reconnect, and the pause after a steady connection.
const PAUSE: Duration = Duration::from_secs(5);
/// The longest pause between failed connections.
const LONGEST_PAUSE: Duration = Duration::from_secs(120);
/// The pause while the issuer is not paired; a later pairing needs no restart.
const UNPAIRED_PAUSE: Duration = Duration::from_secs(60);
/// A connection that lasted this long counts as steady.
const STEADY: Duration = Duration::from_secs(20);
/// The server refuses an inactive-target notice for a note that is not eligible.
const NOT_ELIGIBLE: u16 = 403;
/// The server refuses a checkpoint of an earlier store or credential generation.
const STALE_CHECKPOINT: u16 = 409;

/// The current machine of one issuer.
pub trait MachineSource {
    /// The issuer's machine with a current credential; `None` while it is not paired.
    fn machine(&self) -> impl Future<Output = io::Result<Option<Machine>>>;

    /// The issuer's machine for a hint stream with its renewal deadline and rotation watch.
    fn hint_machine(&self) -> impl Future<Output = io::Result<Option<HintMachine>>>;
}

/// Start the hint consumer of `issuer` on its own thread. It runs until the host ends.
pub fn spawn(
    issuer: &str,
    source: impl MachineSource + Send + 'static,
    registry: Registry,
    probe: impl ProcessProbe + Send + 'static,
) -> io::Result<()> {
    let consumer = Consumer::new(issuer, MachineServer(source), registry, probe);
    std::thread::Builder::new()
        .name(format!("hints-{issuer}"))
        .spawn(move || {
            match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime.block_on(consumer.run()),
                Err(error) => eprintln!("checklist-container-host: no hint runtime: {error}"),
            }
        })?;
    Ok(())
}

/// The server side of the hint stream; a fake replaces it in tests.
pub(crate) trait Server {
    type Stream: HintStream;

    /// Open the stream after `checkpoint`. `None`: the issuer is not paired.
    async fn connect(
        &self,
        checkpoint: Option<&str>,
    ) -> Result<Option<Opened<Self::Stream>>, Error>;

    /// Tell the server that no live channel serves the hint's session.
    async fn inactive(&self, hint: &DeliveryHint) -> Result<(), Error>;

    /// Record a live channel's wake outcome for the exact delivery.
    async fn result(&self, delivery: Uuid, body: Value) -> Result<(), Error>;
}

pub(crate) trait HintStream {
    /// The next frame; `None` when the server ends the stream.
    async fn next(&mut self) -> Result<Option<HintFrame>, Error>;
}

impl HintStream for DeliveryHints {
    async fn next(&mut self) -> Result<Option<HintFrame>, Error> {
        DeliveryHints::next(self).await
    }
}

struct MachineServer<M>(M);

fn state_unavailable(_: io::Error) -> Error {
    Error::Protocol("container machine state unavailable")
}

impl<M: MachineSource> Server for MachineServer<M> {
    type Stream = DeliveryHints;

    async fn connect(
        &self,
        checkpoint: Option<&str>,
    ) -> Result<Option<Opened<DeliveryHints>>, Error> {
        for attempt in 0..2 {
            let Some(lease) = self.0.hint_machine().await.map_err(state_unavailable)? else {
                return Ok(None);
            };
            let before = *lease.rotated.borrow();
            match DeliveryHints::connect(&lease.machine, checkpoint).await {
                Ok(stream) => {
                    return Ok(Some(Opened {
                        stream,
                        renew_after: Some(lease.renew_after),
                        rotated: Some(lease.rotated),
                    }));
                }
                Err(error)
                    if attempt == 0 && rotated_disconnect(&error, &lease.rotated, before) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(None)
    }

    async fn inactive(&self, hint: &DeliveryHint) -> Result<(), Error> {
        let Some(machine) = self.0.machine().await.map_err(state_unavailable)? else {
            return Ok(());
        };
        machine.inactive_delivery_hint(&hint.inactive_body()).await
    }

    async fn result(&self, delivery: Uuid, body: Value) -> Result<(), Error> {
        let machine = self
            .0
            .machine()
            .await
            .map_err(state_unavailable)?
            .ok_or(Error::Protocol("container issuer unpaired"))?;
        let reply = machine.delivery_result(&delivery.to_string(), body).await?;
        (reply["data"]["recorded"] == true)
            .then_some(())
            .ok_or(Error::Protocol("container result was not recorded"))
    }
}

/// What the consumer did with one hint.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Routed {
    /// A live channel serves the session; the note stays queued.
    Live(Serving, Outcome),
    /// No live channel; the server took the inactive-target notice for the sender.
    Inactive,
    /// No live channel, and the server found the note not eligible for a notice.
    NotEligible,
}

impl fmt::Display for Routed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Live(serving, outcome) => write!(
                f,
                "live (shim {}, provider {}); t3_thread_send: {outcome}",
                serving.shim_pid, serving.provider_pid
            ),
            Self::Inactive => f.write_str("no live channel; sender notice sent"),
            Self::NotEligible => f.write_str("no live channel; note not eligible for a notice"),
        }
    }
}

pub(crate) struct Consumer<S, P> {
    issuer: String,
    server: S,
    registry: Registry,
    probe: P,
    checkpoint: Option<String>,
}

impl<S: Server, P: ProcessProbe> Consumer<S, P> {
    pub(crate) fn new(issuer: &str, server: S, registry: Registry, probe: P) -> Self {
        Self {
            issuer: issuer.to_owned(),
            server,
            registry,
            probe,
            checkpoint: None,
        }
    }

    /// Reconnect after each end of the stream, with a growing pause after failures.
    async fn run(mut self) {
        let mut pause = PAUSE;
        loop {
            let started = Instant::now();
            let outcome = self.connection().await;
            let (sleep, next) = self.next_pause(outcome, started.elapsed(), pause);
            pause = next;
            if !sleep.is_zero() {
                tokio::time::sleep(sleep).await;
            }
        }
    }

    /// Read one connection until the server ends it or local renewal triggers before
    /// credential rotation/expiry. In-flight delivery reports finish before closing.
    pub(crate) async fn connection(&mut self) -> Result<Connected, Error> {
        let Some(mut opened) = self.server.connect(self.checkpoint.as_deref()).await? else {
            return Ok(Connected::Unpaired);
        };
        let deadline = opened.renew_after.map(|after| Instant::now() + after);
        loop {
            let frame =
                match next_or_renew(&mut opened.stream, deadline, opened.rotated.as_mut()).await? {
                    NextFrame::Frame(frame) => *frame,
                    NextFrame::Ended => return Ok(Connected::Ended),
                    NextFrame::Renew => return Ok(Connected::Renewed),
                };
            self.report(frame.hint).await?;
            self.checkpoint = Some(frame.checkpoint);
        }
    }

    /// Route one hint and log the outcome: IDs only, no note content. A ready frame has none.
    async fn report(&self, hint: Option<DeliveryHint>) -> Result<(), Error> {
        let Some(hint) = hint else {
            return Ok(());
        };
        let routed = self.route(&hint).await?;
        let (issuer, message) = (&self.issuer, hint.message_id);
        let session = hint.recipient_session_id;
        eprintln!(
            "checklist-container-host: issuer {issuer} note {message} for session {session}: {routed}"
        );
        if let Routed::Live(_, outcome) = routed {
            self.report_outcome(&hint, outcome).await;
        }
        Ok(())
    }

    async fn report_outcome(&self, hint: &DeliveryHint, outcome: Outcome) {
        let Some(wake) = hint.wake.as_ref().filter(|wake| !wake.delivery_id.is_nil()) else {
            return;
        };
        let result = match outcome.refusal_reason() {
            None => json!({"kind":"relayed"}),
            Some(reason) => json!({"kind":"refused","reason":reason}),
        };
        let body = json!({"recipient_session_id":hint.recipient_session_id,
            "recipient_generation":wake.recipient_generation,"container_result":result});
        let delivery = wake.delivery_id;
        // Advance the stream even if the receipt fails. A replay can rerun the provider call.
        if let Err(error) = self.server.result(delivery, body).await {
            eprintln!(
                "checklist-container-host: issuer {} could not record T3 result for delivery {delivery}: {error}",
                self.issuer
            );
        }
    }

    /// Route one hint by the live channels of its session.
    pub(crate) async fn route(&self, hint: &DeliveryHint) -> Result<Routed, Error> {
        if let Some(serving) = self
            .registry
            .serving(hint.recipient_session_id)
            .into_iter()
            .last()
        {
            let outcome = t3::wake(&self.registry, &self.probe, &serving, hint).await;
            return Ok(Routed::Live(serving, outcome));
        }
        match self.server.inactive(hint).await {
            Ok(()) => Ok(Routed::Inactive),
            Err(Error::Http(status)) if status.as_u16() == NOT_ELIGIBLE => Ok(Routed::NotEligible),
            Err(error) => Err(error),
        }
    }

    /// The pause before the next connection and the carried backoff pause.
    /// A stale checkpoint starts again at the head.
    pub(crate) fn next_pause(
        &mut self,
        outcome: Result<Connected, Error>,
        lasted: Duration,
        pause: Duration,
    ) -> (Duration, Duration) {
        match outcome {
            Ok(Connected::Unpaired) => return (UNPAIRED_PAUSE, PAUSE),
            Ok(Connected::Renewed) => {
                let sleep = if lasted >= MIN_RENEW_AGE {
                    Duration::ZERO
                } else {
                    PAUSE
                };
                return (sleep, PAUSE);
            }
            Ok(Connected::Ended) => {}
            Err(Error::Http(status)) if status.as_u16() == STALE_CHECKPOINT => {
                self.checkpoint = None;
            }
            Err(error) => eprintln!(
                "checklist-container-host: issuer {} hint stream: {error}",
                self.issuer
            ),
        }
        let next = if lasted >= STEADY {
            PAUSE
        } else {
            (pause * 2).min(LONGEST_PAUSE)
        };
        (next, next)
    }
}

#[cfg(test)]
mod tests;
