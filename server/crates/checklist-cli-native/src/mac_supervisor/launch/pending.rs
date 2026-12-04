use super::{Admission, ProviderLaunchProof, acknowledge_admission};
use crate::{desktop_providers::claude::macos::ProofRelay, machine_host::mac_channel};
use checklist_client::commands::{
    ConversationProofTarget,
    mcp::channel::{read_frame, write_frame},
};
use serde::Deserialize;
use serde_json::json;
use std::{io, time::Duration};
use tokio::{
    io::BufReader,
    net::UnixStream,
    time::{Instant, sleep, timeout_at},
};
use uuid::Uuid;

pub(super) const BUDGET: Duration = Duration::from_secs(60);
const GREETING_RECHECK: Duration = Duration::from_secs(1);

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Control {
    Deliver {
        sealed_challenge: String,
        attempt: Uuid,
    },
    Confirm,
    Admit,
}

pub(super) struct Delivery {
    pub(super) target: ConversationProofTarget,
    relay: ProofRelay,
}

impl Delivery {
    pub(super) fn pin(
        provider: &dyn ProviderLaunchProof,
        admission: &Admission,
    ) -> io::Result<Option<Self>> {
        let Some((endpoint, reply_address)) = provider.conversation_delivery(&admission.launch)?
        else {
            return Ok(None);
        };
        let relay = ProofRelay::bind(endpoint, reply_address).ok_or_else(refused)?;
        let worker = &admission.launch.process;
        if !relay.matches_worker(worker.pid, worker.uid, worker.started)
            || admission.launch.provider != super::super::provider::Provider::Claude
        {
            return Err(refused());
        }
        Ok(Some(Self {
            target: ConversationProofTarget {
                worker_generation: admission.launch.canonical_conversation()?,
                channel_pin: mac_channel::pin_digest(
                    admission.shim.channel_pin,
                    &admission.shim.process,
                )?,
                native_target: relay.target(),
                delivery_attempt: Uuid::new_v4(),
                reported_uuid: Some(relay.reported_uuid()),
            },
            relay,
        }))
    }

    pub(super) async fn exchange(
        self,
        control: &mut UnixStream,
        channel: &UnixStream,
        deadline: Instant,
        check: impl Fn() -> io::Result<()>,
    ) -> io::Result<()> {
        let verify = || check().and_then(|()| require_deadline(deadline));
        timeout_at(deadline, self.exchange_until(control, channel, verify)).await?
    }

    async fn exchange_until(
        self,
        control: &mut UnixStream,
        channel: &UnixStream,
        check: impl Fn() -> io::Result<()>,
    ) -> io::Result<()> {
        let mut control = BufReader::new(control);
        mac_channel::first_ready(
            confirm(&mut control, &check),
            check_while_waiting_for_greeting(&check),
        )
        .await?;
        self.deliver(&mut control, &check).await?;
        confirm(&mut control, &check).await?;
        let admit = read(&mut control).await?;
        if !matches!(admit, Control::Admit) || !control.buffer().is_empty() {
            return Err(refused());
        }
        acknowledge_admission(channel, &check).await?;
        write_frame(control.get_mut(), &json!({"proof_admitted":true})).await
    }

    async fn deliver(
        &self,
        control: &mut BufReader<&mut UnixStream>,
        check: impl Fn() -> io::Result<()>,
    ) -> io::Result<()> {
        let Control::Deliver {
            sealed_challenge,
            attempt,
        } = read(control).await?
        else {
            return Err(refused());
        };
        if attempt != self.target.delivery_attempt || !valid_sealed(&sealed_challenge) {
            return Err(refused());
        }
        self.relay
            .deliver(attempt, &sealed_challenge, &check)
            .await?;
        check()?;
        write_frame(
            control.get_mut(),
            &json!({"proof_delivery":"transport_written"}),
        )
        .await
    }
}

async fn confirm(
    control: &mut BufReader<&mut UnixStream>,
    check: impl Fn() -> io::Result<()>,
) -> io::Result<()> {
    if !matches!(read(control).await?, Control::Confirm) || !control.buffer().is_empty() {
        return Err(refused());
    }
    check()?;
    write_frame(control.get_mut(), &json!({"proof_current":true})).await
}

async fn check_while_waiting_for_greeting(check: impl Fn() -> io::Result<()>) -> io::Result<()> {
    loop {
        sleep(GREETING_RECHECK).await;
        check()?;
    }
}

async fn read(control: &mut BufReader<&mut UnixStream>) -> io::Result<Control> {
    let frame = read_frame(control, 512).await?.ok_or_else(refused)?;
    serde_json::from_slice(&frame).map_err(|_| refused())
}

fn require_deadline(deadline: Instant) -> io::Result<()> {
    if Instant::now() >= deadline {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "Mac conversation proof expired",
        ));
    }
    Ok(())
}

fn valid_sealed(value: &str) -> bool {
    value.len() == 80
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
}

fn refused() -> io::Error {
    io::Error::other("Mac conversation proof control refused")
}

#[cfg(test)]
mod tests;
