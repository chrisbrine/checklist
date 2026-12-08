use super::{Admission, acknowledge_admission};
use crate::{desktop_providers::claude::macos::ProofRelay, machine_host::mac_channel};
use checklist_cli_native_proof::desktop::NativeRecipient;
use checklist_client::commands::{
    BrokerBinding, ConversationProofTarget,
    mcp::channel::{read_frame, write_frame},
};
use serde::Deserialize;
use serde_json::json;
use std::{
    fs, io,
    os::unix::{fs::PermissionsExt, net::UnixListener},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{
    io::BufReader,
    net::UnixStream,
    time::{Instant, sleep, timeout_at},
};
use uuid::Uuid;

pub(super) const BUDGET: Duration = Duration::from_secs(60);
const GREETING_RECHECK: Duration = Duration::from_secs(1);
const GREETING: &str = "greeting check";
const DELIVERY: &str = "challenge delivery";
const DELIVERED: &str = "reply check";
const ADMISSION: &str = "admission";

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Control {
    Deliver {
        sealed_challenge: String,
        attempt: Uuid,
    },
    Confirm,
    Admit {
        #[serde(default)]
        recipient: Option<NativeRecipient>,
    },
}

pub(super) struct Delivery {
    pub(super) target: ConversationProofTarget,
    relay: ProofRelay,
}

impl Delivery {
    pub(super) fn pin(
        admission: &Admission,
        binding: &BrokerBinding,
        callback: &Callback,
    ) -> io::Result<Self> {
        let app = admission.launch.app.as_ref().ok_or_else(refused)?;
        let relay = ProofRelay::bind(
            app.endpoint.clone(),
            format!("uds:{}", callback.path.display()),
        )
        .ok_or_else(refused)?;
        let worker = &admission.launch.process;
        if !relay.matches_worker(worker.pid, worker.uid, worker.started)
            || admission.launch.provider != super::super::provider::Provider::Claude
        {
            return Err(refused());
        }
        let target = ConversationProofTarget {
            worker_generation: admission.launch.canonical_conversation()?,
            channel_pin: mac_channel::pin_digest(
                admission.shim.channel_pin,
                &admission.shim.process,
            )?,
            native_target: relay.target(),
            delivery_attempt: callback.attempt,
            reported_uuid: Some(relay.reported_uuid()),
            signed_location: None,
        }
        .with_signed_location(
            app.desktop_cdhash(),
            (app.workspace.device, app.workspace.inode),
        );
        binding
            .validate_conversation_proof(&target)
            .map_err(io::Error::other)?;
        Ok(Self { target, relay })
    }

    pub(super) async fn exchange(
        self,
        control: &mut UnixStream,
        channel: &UnixStream,
        deadline: Instant,
        check: impl Fn() -> io::Result<()>,
    ) -> io::Result<Option<NativeRecipient>> {
        let verify = || check().and_then(|()| require_deadline(deadline));
        timeout_at(deadline, self.exchange_until(control, channel, verify)).await?
    }

    async fn exchange_until(
        self,
        control: &mut UnixStream,
        channel: &UnixStream,
        check: impl Fn() -> io::Result<()>,
    ) -> io::Result<Option<NativeRecipient>> {
        let mut control = BufReader::new(control);
        mac_channel::first_ready(
            confirm(&mut control, GREETING, async || {
                self.relay.verify_peer(&check).await
            }),
            check_while_waiting_for_greeting(&check),
        )
        .await?;
        self.deliver(&mut control, &check).await?;
        confirm(&mut control, DELIVERED, async || check()).await?;
        let Control::Admit { recipient } = read(&mut control, ADMISSION).await? else {
            return Err(unexpected(ADMISSION));
        };
        if !control.buffer().is_empty() {
            return Err(unexpected(ADMISSION));
        }
        acknowledge_admission(channel, &check).await?;
        write_frame(control.get_mut(), &json!({"proof_admitted":true})).await?;
        Ok(recipient)
    }

    async fn deliver(
        &self,
        control: &mut BufReader<&mut UnixStream>,
        check: impl Fn() -> io::Result<()>,
    ) -> io::Result<()> {
        let Control::Deliver {
            sealed_challenge,
            attempt,
        } = read(control, DELIVERY).await?
        else {
            return Err(unexpected(DELIVERY));
        };
        if attempt != self.target.delivery_attempt || !valid_sealed(&sealed_challenge) {
            return Err(unexpected(DELIVERY));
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

// Keep the callback listener open through the proof. The native MCP tool call
// is the only receipt that can finish enrollment.
pub(super) struct Callback {
    attempt: Uuid,
    path: PathBuf,
    socket: UnixListener,
}

impl Callback {
    pub(super) fn bind() -> io::Result<Self> {
        let attempt = Uuid::new_v4();
        let path = Path::new(super::super::provision::DIRECTORY).join(format!("p-{attempt}.sock"));
        let socket = UnixListener::bind(&path)?;
        let callback = Self {
            attempt,
            path,
            socket,
        };
        fs::set_permissions(&callback.path, fs::Permissions::from_mode(0o622))?;
        Ok(callback)
    }

    pub(super) fn listener(&self) -> io::Result<tokio::net::UnixListener> {
        let socket = self.socket.try_clone()?;
        socket.set_nonblocking(true)?;
        tokio::net::UnixListener::from_std(socket)
    }
}

impl Drop for Callback {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

async fn confirm(
    control: &mut BufReader<&mut UnixStream>,
    step: &str,
    check: impl AsyncFnOnce() -> io::Result<()>,
) -> io::Result<()> {
    if !matches!(read(control, step).await?, Control::Confirm) || !control.buffer().is_empty() {
        return Err(unexpected(step));
    }
    check().await?;
    write_frame(control.get_mut(), &json!({"proof_current":true})).await
}

async fn check_while_waiting_for_greeting(check: impl Fn() -> io::Result<()>) -> io::Result<()> {
    loop {
        sleep(GREETING_RECHECK).await;
        check()?;
    }
}

// The broker closes the control channel when its own proof step fails, for
// example when the native reply does not match. Name the step that saw it.
async fn read(control: &mut BufReader<&mut UnixStream>, step: &str) -> io::Result<Control> {
    let frame = read_frame(control, 512)
        .await?
        .ok_or_else(|| refused_at(step, "the broker closed the control channel"))?;
    serde_json::from_slice(&frame).map_err(|_| unexpected(step))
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

pub(super) fn valid_sealed(value: &str) -> bool {
    value.len() == 80
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
}

fn refused() -> io::Error {
    io::Error::other("Mac conversation proof control refused")
}

fn unexpected(step: &str) -> io::Error {
    refused_at(step, "unexpected control frame")
}

fn refused_at(step: &str, reason: &str) -> io::Error {
    io::Error::other(format!(
        "Mac conversation proof control refused at {step}: {reason}"
    ))
}

#[cfg(test)]
mod tests;
