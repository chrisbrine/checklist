//! CL-615: a later range lease of a read over 8 MiB replays a stored but
//! unsigned lease under the same admitted command ID, with the CL-609 bounds.
use super::{
    BoundObjects, LiveBinding,
    tests::{
        RANGE_BYTES, WorkspaceSink, deadline, lease, original_download, release_replies, success,
    },
};
use crate::commands::{
    Digest,
    mcp::{
        channel::SourceCapture,
        tests::upload_retry::{PROOF, Reply, scripted_server_with},
    },
};
use serde_json::{Value, json};
use std::sync::{Arc, atomic::AtomicBool};
use uuid::Uuid;

/// The object route's reply when it stored the lease but could not sign it.
fn unavailable(command: Uuid) -> Reply {
    let body = json!({"command_id":command,"error":{"code":"RECEIPT_UNAVAILABLE","details":{}}});
    Reply::Json("503 Service Unavailable", body)
}

struct Fixture {
    bytes: Vec<u8>,
    digest: Digest,
    object: Uuid,
    holds: (Uuid, Uuid),
    command: Uuid,
}

impl Fixture {
    fn new() -> Self {
        let bytes: Vec<u8> = (0..RANGE_BYTES + 7).map(|i| (i % 251) as u8).collect();
        let digest = Digest::hash(&bytes);
        let (object, command) = (Uuid::new_v4(), Uuid::new_v4());
        Self {
            bytes,
            digest,
            object,
            holds: (Uuid::new_v4(), Uuid::new_v4()),
            command,
        }
    }

    fn size(&self) -> u64 {
        self.bytes.len() as u64
    }

    fn first(&self, origin: &str) -> Value {
        let range = 0..RANGE_BYTES;
        let hold = (self.object, self.holds.0);
        success(lease(
            origin,
            hold,
            range,
            self.size(),
            self.digest,
            "original",
        ))
    }

    /// The first range, then the admission for the second lease and its replies.
    fn script(&self, origin: &str, unavailable_replies: usize) -> Vec<Reply> {
        let head = self.bytes[..RANGE_BYTES as usize].to_vec();
        let mut script = vec![Reply::Range(0, self.size(), head)];
        let admitted = json!({"command_id":self.command,"command_admission":PROOF});
        script.push(Reply::Json("200 OK", admitted));
        script.extend((0..unavailable_replies).map(|_| unavailable(self.command)));
        if unavailable_replies <= 2 {
            let range = RANGE_BYTES..self.size();
            let hold = (self.object, self.holds.1);
            let rest = lease(origin, hold, range, self.size(), self.digest, "original");
            let reply =
                json!({"command_id":self.command,"command_outcome":"succeeded","data":rest});
            script.push(Reply::Json("200 OK", reply));
            let tail = self.bytes[RANGE_BYTES as usize..].to_vec();
            script.push(Reply::Range(RANGE_BYTES, self.size(), tail));
            script.extend(release_replies(self.holds.1));
        }
        script.extend(release_replies(self.holds.0));
        script
    }

    /// Run the download and return the reply and every lease request.
    async fn read(&self, unavailable_replies: usize) -> (Value, Vec<String>) {
        let mut initial = Value::Null;
        let (session, requests) = scripted_server_with(|origin| {
            initial = self.first(origin);
            self.script(origin, unavailable_replies)
        })
        .await;
        let sink = WorkspaceSink {
            digest: self.digest,
            published: Arc::new(AtomicBool::new(false)),
        };
        let source: Arc<dyn SourceCapture> = Arc::new(sink);
        let mut supervisor = async |_| Ok(None);
        let mut check = LiveBinding::new(Some(&source), &mut supervisor);
        let result = original_download(&check)
            .unwrap()
            .deliver(&mut BoundObjects(&session, &mut check), initial, deadline())
            .await;
        let leases = requests
            .await
            .unwrap()
            .into_iter()
            .filter(|request| request.path == "/v1/commands/attachment_read")
            .map(|request| request.headers)
            .collect();
        (result, leases)
    }
}

fn assert_same_command(leases: &[String], command: Uuid, count: usize) {
    assert_eq!(leases.len(), count, "{leases:?}");
    for headers in leases {
        assert!(
            headers.contains(&format!("checklist-command-id: {command}\r\n")),
            "{headers}"
        );
    }
}

#[tokio::test]
async fn a_later_range_lease_replays_an_unsigned_receipt_under_its_command_id() {
    let fixture = Fixture::new();
    let (result, leases) = fixture.read(2).await;
    let data = &result["result"]["structuredContent"]["data"];
    assert_eq!(result["result"]["isError"], false, "{result}");
    assert_eq!(data["content"]["length"], fixture.size());
    assert_eq!(data["content"]["sha256"], json!(fixture.digest));
    assert_same_command(&leases, fixture.command, 3);
}

#[tokio::test]
async fn a_later_range_lease_stops_after_two_replays() {
    let fixture = Fixture::new();
    let (result, leases) = fixture.read(3).await;
    let error = &result["result"]["structuredContent"]["error"];
    assert_eq!(error["code"], "ATTACHMENT_LEASE_REFUSED", "{result}");
    assert_eq!(error["details"]["server_error"], "RECEIPT_UNAVAILABLE");
    assert_eq!(error["details"]["command_id"], json!(fixture.command));
    assert_same_command(&leases, fixture.command, 3);
}
