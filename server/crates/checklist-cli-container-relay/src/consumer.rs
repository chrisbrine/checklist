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
use tokio::{runtime::Builder, sync::watch, time::Instant};
use uuid::Uuid;

const PAUSE: Duration = Duration::from_secs(5);
const LONGEST_PAUSE: Duration = Duration::from_secs(120);
const UNPAIRED_PAUSE: Duration = Duration::from_secs(60);
const STEADY: Duration = Duration::from_secs(20);
const NOT_ELIGIBLE: u16 = 403;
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
        .spawn(
            move || match Builder::new_current_thread().enable_all().build() {
                Ok(runtime) => runtime.block_on(consumer.run()),
                Err(error) => eprintln!("checklist-container-host: no hint runtime: {error}"),
            },
        )?;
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

fn retryable_connect(error: Error, rotated: &watch::Receiver<u64>, before: u64) -> (Error, bool) {
    let retry = rotated_disconnect(&error, rotated, before);
    (error, retry)
}

impl<M: MachineSource> MachineServer<M> {
    async fn connect_once(
        &self,
        checkpoint: Option<&str>,
    ) -> Result<Option<Opened<DeliveryHints>>, (Error, bool)> {
        let lease = self
            .0
            .hint_machine()
            .await
            .map_err(|e| (state_unavailable(e), false))?;
        let Some(lease) = lease else {
            return Ok(None);
        };
        let before = *lease.rotated.borrow();
        match DeliveryHints::connect(&lease.machine, checkpoint).await {
            Ok(stream) => Ok(Some(Opened {
                stream,
                renew_after: Some(lease.renew_after),
                rotated: Some(lease.rotated),
            })),
            Err(error) => Err(retryable_connect(error, &lease.rotated, before)),
        }
    }
}

impl<M: MachineSource> Server for MachineServer<M> {
    type Stream = DeliveryHints;

    async fn connect(
        &self,
        checkpoint: Option<&str>,
    ) -> Result<Option<Opened<DeliveryHints>>, Error> {
        match self.connect_once(checkpoint).await {
            Ok(opened) => Ok(opened),
            Err((_, true)) => self.connect_once(checkpoint).await.map_err(|(e, _)| e),
            Err((error, false)) => Err(error),
        }
    }

    async fn inactive(&self, hint: &DeliveryHint) -> Result<(), Error> {
        let Some(machine) = self.0.machine().await.map_err(state_unavailable)? else {
            return Ok(());
        };
        machine.inactive_delivery_hint(&hint.inactive_body()).await
    }

    async fn result(&self, delivery: Uuid, body: Value) -> Result<(), Error> {
        let m = self.0.machine().await.map_err(state_unavailable)?;
        let machine = m.ok_or(Error::Protocol("container issuer unpaired"))?;
        let reply = machine.delivery_result(&delivery.to_string(), body).await?;
        (reply["data"]["recorded"] == true)
            .then_some(())
            .ok_or(Error::Protocol("container result was not recorded"))
    }
}

/// What the consumer did with one hint.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Routed {
    Live(Serving, Outcome),
    Inactive,
    NotEligible,
}

impl fmt::Display for Routed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Live(s, o) => write!(
                f,
                "live (shim {}, provider {}); t3_thread_send: {o}",
                s.shim_pid, s.provider_pid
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
        let (issuer, checkpoint) = (issuer.to_owned(), None);
        Self {
            issuer,
            server,
            registry,
            probe,
            checkpoint,
        }
    }

    /// Reconnect after each end of the stream, with a growing pause after failures.
    async fn run(mut self) {
        let mut pause = PAUSE;
        loop {
            pause = self.step(pause).await;
        }
    }

    async fn step(&mut self, pause: Duration) -> Duration {
        let started = Instant::now();
        let outcome = self.connection().await;
        let (sleep, next) = self.next_pause(outcome, started.elapsed(), pause);
        if !sleep.is_zero() {
            tokio::time::sleep(sleep).await;
        }
        next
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

    async fn report(&self, hint: Option<DeliveryHint>) -> Result<(), Error> {
        let Some(hint) = hint else {
            return Ok(());
        };
        let routed = self.route(&hint).await?;
        eprintln!(
            "checklist-container-host: issuer {} note {} for session {}: {routed}",
            self.issuer, hint.message_id, hint.recipient_session_id
        );
        if let Routed::Live(_, outcome) = routed {
            self.report_outcome(&hint, outcome).await;
        }
        Ok(())
    }

    async fn report_outcome(&self, hint: &DeliveryHint, outcome: Outcome) {
        let Some(wake) = hint.wake.as_ref().filter(|w| !w.delivery_id.is_nil()) else {
            return;
        };
        let result = match outcome.refusal_reason() {
            None => json!({"kind":"relayed"}),
            Some(reason) => json!({"kind":"refused","reason":reason}),
        };
        let body = json!({"recipient_session_id":hint.recipient_session_id,
            "recipient_generation":wake.recipient_generation,"container_result":result});
        if let Err(error) = self.server.result(wake.delivery_id, body).await {
            eprintln!(
                "checklist-container-host: issuer {} could not record T3 result for delivery {}: {error}",
                self.issuer, wake.delivery_id
            );
        }
    }

    /// Route one hint by the live channels of its session.
    pub(crate) async fn route(&self, hint: &DeliveryHint) -> Result<Routed, Error> {
        if let Some(serving) = self.registry.serving(hint.recipient_session_id).pop() {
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
    pub(crate) fn next_pause(
        &mut self,
        outcome: Result<Connected, Error>,
        lasted: Duration,
        pause: Duration,
    ) -> (Duration, Duration) {
        match outcome {
            Ok(Connected::Unpaired) => return (UNPAIRED_PAUSE, PAUSE),
            Ok(Connected::Renewed) => return (renew_sleep(lasted), PAUSE),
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

fn renew_sleep(lasted: Duration) -> Duration {
    if lasted >= MIN_RENEW_AGE {
        Duration::ZERO
    } else {
        PAUSE
    }
}

#[cfg(test)]
mod tests;
