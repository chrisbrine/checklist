use checklist_cli_native_proof::desktop::NativeRecipient;
use checklist_client::commands::{BrokerBinding, ConversationProofTarget};
use checklist_client::commands::{
    FRAME_BYTES,
    mcp::channel::{decode_frame, read_frame_into, read_value, write_frame},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeMap, future, io, sync::Mutex, time::Duration};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, BufReader},
    net::{
        UnixStream,
        unix::{OwnedReadHalf, OwnedWriteHalf},
    },
    sync::{mpsc, oneshot},
    time::{Instant, sleep_until, timeout},
};
use uuid::Uuid;

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SharedRequest {
    #[serde(skip)]
    AwaitControl,
    Candidate {
        thread: Uuid,
        attempt: Uuid,
    },
    Admit {
        thread: Uuid,
        attempt: Uuid,
        recipient: Option<NativeRecipient>,
    },
    Deliver {
        thread: Uuid,
        attempt: Uuid,
        sealed_challenge: String,
    },
    Verify {
        thread: Uuid,
        attempt: Uuid,
    },
    Release {
        thread: Uuid,
        attempt: Uuid,
    },
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SharedCandidate {
    pub binding: BrokerBinding,
    pub target: ConversationProofTarget,
    pub workspace: String,
    pub machine_credentials: Value,
}

type Reply = oneshot::Sender<Value>;
type Exchange = (SharedRequest, Option<Reply>);

pub struct SharedController {
    send: mpsc::Sender<Exchange>,
    releases: mpsc::Sender<SharedRequest>,
    attempts: Mutex<BTreeMap<Uuid, Uuid>>,
}

pub struct SharedControlInbox {
    requests: mpsc::Receiver<Exchange>,
    releases: mpsc::Receiver<SharedRequest>,
}

pub fn shared_controller() -> (SharedController, SharedControlInbox) {
    let (send, requests) = mpsc::channel(1);
    // One retirement per resident thread plus the request in flight and the
    // one queued request. Drain retirements before starting the next exchange.
    let (releases, deferred) = mpsc::channel(super::shared_channel::THREAD_LIMIT + 2);
    (
        SharedController {
            send,
            releases,
            attempts: Mutex::new(BTreeMap::new()),
        },
        SharedControlInbox {
            requests,
            releases: deferred,
        },
    )
}

impl SharedController {
    pub async fn request(&self, request: SharedRequest) -> io::Result<Value> {
        if let SharedRequest::Release { thread, attempt } = request {
            return self.defer_release(thread, attempt);
        }
        let permit = self.send.reserve().await.map_err(|_| refused())?;
        let candidate = if let SharedRequest::Candidate { thread, attempt } = request {
            self.attempts
                .lock()
                .map_err(|_| refused())?
                .insert(thread, attempt);
            Some((thread, attempt))
        } else {
            None
        };
        let (send, reply) = oneshot::channel();
        permit.send((request, Some(send)));
        let value = reply.await.map_err(|_| refused())?;
        if let Some((thread, attempt)) = candidate
            && value.get("candidate").is_none()
        {
            self.forget(thread, attempt)?;
        }
        Ok(value)
    }

    fn defer_release(&self, thread: Uuid, attempt: Uuid) -> io::Result<Value> {
        if self.forget(thread, attempt)? {
            self.releases
                .try_send(SharedRequest::Release { thread, attempt })
                .map_err(|_| refused())?;
        }
        Ok(Value::Null)
    }

    fn forget(&self, thread: Uuid, attempt: Uuid) -> io::Result<bool> {
        let mut attempts = self.attempts.lock().map_err(|_| refused())?;
        if attempts.get(&thread) == Some(&attempt) {
            attempts.remove(&thread);
            return Ok(true);
        }
        Ok(false)
    }
}

pub async fn shared_control_loop(
    input: &mut (impl AsyncBufRead + Unpin),
    output: &mut (impl AsyncWrite + Unpin),
    mut inbox: SharedControlInbox,
) -> io::Result<()> {
    loop {
        let Some((request, reply)) = next_request(input, &mut inbox).await? else {
            return Ok(());
        };
        if reply.as_ref().is_some_and(Reply::is_closed) {
            continue;
        }
        let value = match request {
            SharedRequest::AwaitControl => Value::Null,
            request => round_trip(input, output, request).await?,
        };
        if let Some(reply) = reply {
            let _ = reply.send(value);
        }
    }
}

async fn round_trip(
    input: &mut (impl AsyncBufRead + Unpin),
    output: &mut (impl AsyncWrite + Unpin),
    request: SharedRequest,
) -> io::Result<Value> {
    let budget = if matches!(
        request,
        SharedRequest::Verify { .. } | SharedRequest::Release { .. }
    ) {
        Duration::from_secs(2)
    } else {
        Duration::from_secs(12)
    };
    timeout(budget, async {
        write_frame(output, &serde_json::to_value(request)?).await?;
        read_value(input).await
    })
    .await?
}

async fn next_request(
    input: &mut (impl AsyncBufRead + Unpin),
    inbox: &mut SharedControlInbox,
) -> io::Result<Option<Exchange>> {
    let control_event = async {
        if input.fill_buf().await?.is_empty() {
            Ok(None)
        } else {
            Err(refused())
        }
    };
    tokio::select! {
        biased;
        _result = control_event => _result,
        Some(_release) = inbox.releases.recv() => Ok(Some((_release, None))),
        _request = inbox.requests.recv() => Ok(_request),
    }
}

fn refused() -> io::Error {
    io::Error::other("unverified Codex broker controller")
}

pub struct SupervisorControl {
    input: BufReader<OwnedReadHalf>,
    output: OwnedWriteHalf,
    buffer: Vec<u8>,
}

pub enum SupervisorEvent {
    Request(SharedRequest),
    Expiry,
    Closed,
}

impl SupervisorControl {
    pub fn new(stream: UnixStream) -> Self {
        let (input, output) = stream.into_split();
        Self {
            input: BufReader::new(input),
            output,
            buffer: Vec::new(),
        }
    }

    pub async fn receive(&mut self, expiry: Option<Instant>) -> io::Result<SupervisorEvent> {
        tokio::select! {
            biased;
            () = expires_at(expiry) => Ok(SupervisorEvent::Expiry),
            _frame = read_frame_into(&mut self.input, FRAME_BYTES, &mut self.buffer) => {
                let Some(frame) = _frame? else { return Ok(SupervisorEvent::Closed); };
                Ok(SupervisorEvent::Request(serde_json::from_value(decode_frame(&frame)?)?))
            }
        }
    }

    pub async fn reply(&mut self, response: Value) -> io::Result<()> {
        timeout(
            Duration::from_secs(2),
            write_frame(&mut self.output, &response),
        )
        .await?
    }
}

async fn expires_at(deadline: Option<Instant>) {
    if let Some(deadline) = deadline {
        sleep_until(deadline).await;
    } else {
        future::pending::<()>().await;
    }
}
