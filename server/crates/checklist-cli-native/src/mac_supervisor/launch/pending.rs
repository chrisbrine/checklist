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
    time::{Instant, timeout_at},
};
use uuid::Uuid;

pub(super) const BUDGET: Duration = Duration::from_secs(60);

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
        self.deliver(&mut control, &check).await?;
        let confirm = read(&mut control).await?;
        if !matches!(confirm, Control::Confirm) || !control.buffer().is_empty() {
            return Err(refused());
        }
        check()?;
        write_frame(control.get_mut(), &json!({"proof_current":true})).await?;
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
        check()?;
        self.relay.deliver(attempt, &sealed_challenge).await?;
        check()?;
        write_frame(
            control.get_mut(),
            &json!({"proof_delivery":"transport_written"}),
        )
        .await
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
mod tests {
    use super::*;
    use crate::desktop_providers::claude::{Endpoint, peer::Peer};
    use checklist_client::commands::Digest;

    #[tokio::test]
    async fn mac_supervisor_pending_control_rejects_early_admission_and_wrong_attempt() {
        reject_request(json!({"kind":"admit"})).await;
        reject_request(json!({
            "kind":"deliver","sealed_challenge":"A".repeat(80),"attempt":Uuid::new_v4()
        }))
        .await;
    }

    async fn reject_request(request: serde_json::Value) {
        let route = fixture();
        let (mut control, mut broker) = UnixStream::pair().unwrap();
        let (channel, shim) = UnixStream::pair().unwrap();
        write_frame(&mut broker, &request).await.unwrap();
        let result = route
            .exchange(&mut control, &channel, Instant::now() + BUDGET, || {
                panic!("no proof expected")
            })
            .await;
        assert!(result.is_err());
        assert_eq!(
            shim.try_read(&mut [0]).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    }

    fn fixture() -> Delivery {
        let conversation = Uuid::new_v4();
        let relay = ProofRelay::bind(
            Endpoint {
                conversation,
                peer: Peer {
                    pid: 50,
                    uid: 501,
                    started_at: 4,
                },
                path: "/fixture/50.sock".into(),
                device: 12,
                inode: 34,
            },
            "uds:/fixture/owner.sock".into(),
        )
        .unwrap();
        Delivery {
            target: ConversationProofTarget {
                worker_generation: uuid::Builder::from_custom_bytes([1; 16]).into_uuid(),
                channel_pin: Digest::hash(b"fixture"),
                native_target: relay.target(),
                delivery_attempt: Uuid::new_v4(),
                reported_uuid: Some(conversation),
            },
            relay,
        }
    }
}
