//! Consume agent attachment leases at the broker, before the reply crosses into
//! a workspace without object network access.

mod bytes;
mod hold;
mod lease;
mod refusal;

use crate::{Error, command::Admission, frames::attachment_byte_call};
use bytes::Output;
use hold::Hold;
use lease::Lease;
use refusal::Refusal;
use reqwest::{Client, Url};
use serde_json::{Value, json};
use std::{io, ops::Range, time::Duration};
use tokio::{
    net::UnixStream,
    time::{Instant, timeout_at},
};

const RELEASE_BUDGET: Duration = Duration::from_secs(5);
const BASE_DOWNLOAD_BUDGET: Duration = Duration::from_secs(60);
const BYTES_PER_EXTRA_SECOND: u64 = 1024 * 1024;
const OBJECT_LIMIT: u64 = 1024 * 1024 * 1024;
pub const WORKSPACE_ATTACHMENT_PREFIX: &str = ".checklist-attachment-";
type Result<T> = std::result::Result<T, Refusal>;

/// Broker downloads are workspace files, but are not automatic source inputs.
pub fn is_workspace_attachment(path: &str) -> bool {
    path.strip_prefix(WORKSPACE_ATTACHMENT_PREFIX)
        .is_some_and(|id| crate::command::canonical_id(id).is_ok())
}

#[cfg(test)]
#[test]
fn workspace_attachment_names_match_only_root_exports() {
    let name = format!("{WORKSPACE_ATTACHMENT_PREFIX}{}", uuid::Uuid::new_v4());
    assert!(is_workspace_attachment(&name));
    assert!(!is_workspace_attachment(&format!("subfolder/{name}")));
    assert!(!is_workspace_attachment(&format!("{name}.txt")));
    assert!(!is_workspace_attachment(".checklist-attachment-notes"));
}

pub struct Download {
    project: String,
    attachment: String,
    representation: String,
    version: Option<i64>,
    whole: bool,
}

/// Local broker authority and the requests it sends on the enrolled session.
pub trait Broker {
    type Cleanup: HoldRelease;
    fn cleanup(&self) -> Self::Cleanup;
    fn object_client(&self) -> &Client;
    fn permits_fixture_url(&self, url: &Url) -> bool;
    fn verify(&mut self) -> impl Future<Output = std::result::Result<(), Error>>;
    fn command(
        &mut self,
        name: &'static str,
        args: Value,
    ) -> impl Future<Output = std::result::Result<Value, Error>>;
    /// Mint one command admission that a replay can reuse.
    fn admit(&mut self) -> impl Future<Output = std::result::Result<Admission, Error>>;
    /// Send a command under an admission the caller holds, so a replay keeps its ID.
    fn admitted_command(
        &mut self,
        name: &'static str,
        args: &Value,
        admission: &Admission,
    ) -> impl Future<Output = std::result::Result<Value, Error>>;
    fn file(&self, length: u64, deadline: Instant) -> io::Result<(UnixStream, String)>;
    fn verify_workspace(&self) -> io::Result<()>;
}

/// The enrolled session can still close its own hold after the native channel ends.
pub trait HoldRelease: Send + 'static {
    fn release(
        &self,
        args: Value,
    ) -> impl Future<Output = std::result::Result<Value, Error>> + Send;
}

/// Request a bounded first lease without changing the caller's command intent.
pub fn prepare(request: &mut Value) -> Option<Download> {
    if !attachment_byte_call(request) {
        return None;
    }
    let args = &request["params"]["arguments"];
    let representation = args["representation"].as_str()?;
    let call = Download {
        project: args["project_id"].as_str()?.to_owned(),
        attachment: args["attachment_id"].as_str()?.to_owned(),
        representation: representation.to_owned(),
        version: args["object_version"].as_i64(),
        whole: args.get("offset").is_none() && args.get("length").is_none(),
    };
    if call.whole && request["params"].get("_meta").is_none_or(Value::is_object) {
        request["params"]["_meta"]["checklist/bounded-attachment-read"] = json!(true);
        request["params"]["_meta"]["checklist/stream-attachment-read"] = json!(true);
    }
    Some(call)
}

impl Download {
    pub async fn deliver(
        self,
        broker: &mut impl Broker,
        mut reply: Value,
        deadline: Instant,
    ) -> Value {
        if !is_lease_reply(&reply) {
            return reply;
        }
        let envelope = &mut reply["result"]["structuredContent"];
        let command = envelope["command_id"].clone();
        let result = self.download(broker, envelope, deadline).await;
        match result {
            Ok(()) => {
                reply["result"]["content"] = json!([{
                    "type":"text", "text":envelope.to_string()
                }]);
                reply["result"]["isError"] = json!(false);
                reply
            }
            Err(refusal) => refusal.reply(reply["id"].clone(), command),
        }
    }

    async fn download(
        &self,
        broker: &mut impl Broker,
        envelope: &mut Value,
        deadline: Instant,
    ) -> Result<()> {
        let mut data = std::mem::take(&mut envelope["data"]);
        let hold = Hold::new(broker.cleanup(), &self.project, &data)?;
        let lease = match Lease::parse(&data, self) {
            Ok(lease) => lease,
            Err(refusal) => {
                hold.close(broker).await?;
                return Err(refusal);
            }
        };
        let selection = if self.whole {
            0..lease.size
        } else {
            lease.offset..lease.end()
        };
        let length = selection.end - selection.start;
        let transfer_bytes = if !self.whole && lease.chunk_sha256.is_some() {
            length
        } else {
            lease.size
        };
        let effective = size_matched_deadline(transfer_bytes, deadline);
        let content = self
            .verified_content(broker, (&data, &lease, hold), selection, effective)
            .await?;
        project_content(&mut data, self.whole, &lease, length, content);
        envelope["data"] = data;
        Ok(())
    }

    async fn verified_content<B: Broker>(
        &self,
        broker: &mut B,
        (data, lease, mut hold): (&Value, &Lease, Hold<B::Cleanup>),
        selection: Range<u64>,
        deadline: Instant,
    ) -> Result<Value> {
        // Reserve a release window for the last range and for the anchor, even if
        // the GET times out. Workspace publication gets the rest of the request.
        let transfer_by = deadline - 2 * RELEASE_BUDGET - Duration::from_secs(1);
        let replay;
        let anchor = if lease.size != 0 && !data["transfer"].is_object() {
            hold.close(broker).await?;
            let (replay_offset, replay_length) = replay_range(lease, self.whole);
            replay = self
                .acquire_before(broker, lease, replay_offset, replay_length, transfer_by)
                .await?;
            hold = Hold::new(broker.cleanup(), &self.project, &replay)?;
            &replay
        } else {
            data
        };
        let result = self
            .collect(broker, (anchor, lease), selection, (transfer_by, deadline))
            .await;
        hold.close(broker).await?;
        broker.verify().await.map_err(binding_error)?;
        result?.publish(broker, deadline).await
    }

    async fn collect(
        &self,
        broker: &mut impl Broker,
        (anchor, first): (&Value, &Lease),
        selection: Range<u64>,
        (transfer_by, deadline): (Instant, Instant),
    ) -> Result<bytes::VerifiedOutput> {
        let mut output = Output::new(broker, selection, deadline)?;
        let anchor_lease = Lease::parse(anchor, self)?;
        first.check_same_object(&anchor_lease)?;
        if let Some(expected_chunk) = direct_chunk(self.whole, first, &anchor_lease) {
            copy_before(broker, (anchor, &anchor_lease), &mut output, transfer_by).await?;
            return output.verify_chunk(expected_chunk);
        }
        let mut offset = 0;
        if anchor_lease.offset == 0 {
            offset = copy_before(broker, (anchor, &anchor_lease), &mut output, transfer_by).await?;
        }
        self.collect_remaining(broker, first, offset, &mut output, transfer_by)
            .await?;
        output.verify(first)
    }

    async fn collect_remaining(
        &self,
        broker: &mut impl Broker,
        first: &Lease,
        mut offset: u64,
        output: &mut Output,
        transfer_by: Instant,
    ) -> Result<()> {
        while offset < first.size {
            let data = self
                .acquire_before(broker, first, offset, lease::RANGE_BYTES, transfer_by)
                .await?;
            let hold = Hold::new(broker.cleanup(), &self.project, &data)?;
            let result = self
                .copy_range(broker, (&data, first, offset), output, transfer_by)
                .await;
            hold.close(broker).await?;
            offset = result?;
        }
        Ok(())
    }

    async fn copy_range(
        &self,
        broker: &mut impl Broker,
        (data, first, offset): (&Value, &Lease, u64),
        output: &mut Output,
        deadline: Instant,
    ) -> Result<u64> {
        let lease = Lease::parse(data, self)?;
        refusal::first_difference("range", &[("offset", json!(offset), json!(lease.offset))])?;
        first.check_same_object(&lease)?;
        copy_before(broker, (data, &lease), output, deadline).await
    }

    async fn acquire_before(
        &self,
        broker: &mut impl Broker,
        first: &Lease,
        offset: u64,
        length: u64,
        deadline: Instant,
    ) -> Result<Value> {
        timeout_at(deadline, self.acquire(broker, (offset, length), first, deadline))
            .await
            .map_err(|_| Refusal::from("ATTACHMENT_DOWNLOAD_TIMEOUT"))?
    }
}

async fn copy_before(
    broker: &mut impl Broker,
    (data, lease): (&Value, &Lease),
    output: &mut Output,
    deadline: Instant,
) -> Result<u64> {
    timeout_at(deadline, lease.copy(broker, data, output))
        .await
        .unwrap_or(Err("ATTACHMENT_DOWNLOAD_TIMEOUT".into()))
}

fn replay_range(lease: &Lease, whole: bool) -> (u64, u64) {
    if whole {
        (0, lease::RANGE_BYTES)
    } else {
        (lease.offset, lease.length)
    }
}

fn project_content(data: &mut Value, whole: bool, lease: &Lease, length: u64, content: Value) {
    let fields = data.as_object_mut().expect("validated lease object");
    for key in [
        "transfer",
        "read_hold_id",
        "read_hold_expires_at",
        "chunk_sha256",
    ] {
        fields.remove(key);
    }
    let offset = if whole { 0 } else { lease.offset };
    data["offset"] = json!(offset);
    data["length"] = json!(length);
    data["next_offset"] = json!(offset + length);
    data["eof"] = json!(offset + length == lease.size);
    data["content"] = content;
}

fn direct_chunk(
    whole: bool,
    first: &Lease,
    anchor: &Lease,
) -> Option<checklist_domain::identity::Digest> {
    if whole || anchor.offset != first.offset || anchor.length != first.length {
        return None;
    }
    anchor.chunk_sha256
}

fn size_matched_deadline(length: u64, outer: Instant) -> Instant {
    let extra = Duration::from_secs(length / BYTES_PER_EXTRA_SECOND);
    let scaled = Instant::now() + BASE_DOWNLOAD_BUDGET + extra;
    outer.min(scaled)
}

fn binding_error(_: Error) -> Refusal {
    "NOT_AUTHORIZED".into()
}

/// Only a successful reply that carries no error holds a lease. The server can
/// report an unavailable receipt projection with a succeeded command outcome;
/// that refusal reaches the caller unchanged, with its command ID and details.
fn is_lease_reply(reply: &Value) -> bool {
    let result = &reply["result"];
    let envelope = &result["structuredContent"];
    envelope["command_outcome"] == "succeeded"
        && envelope.get("error").is_none()
        && result["isError"] != true
}
