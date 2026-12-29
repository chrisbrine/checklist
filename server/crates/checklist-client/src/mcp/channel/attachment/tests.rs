use super::*;
use serde_json::json;
use std::{ops::Range, time::Duration};
pub(super) const RANGE_BYTES: u64 = 8 * 1024 * 1024;
use crate::commands::{
    Digest,
    mcp::{
        channel::SourceCapture,
        tests::upload_retry::{PROOF, Reply, scripted_server_with},
    },
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;

#[tokio::test]
async fn container_attachment_inline_preview_releases_hold() {
    let result = small_read(false).await;
    let data = &result["result"]["structuredContent"]["data"];
    assert_eq!(data["representation"], "preview");
    assert_eq!(data["content"]["text"], "review notes");
    assert_eq!(data["content"]["length"], 12);
    assert_eq!(
        data["content"]["sha256"],
        json!(Digest::hash(b"review notes"))
    );
    assert!(data.get("transfer").is_none() && data.get("read_hold_id").is_none());
}

#[tokio::test]
async fn container_attachment_sha_mismatch_releases_hold_and_refuses_bytes() {
    let result = small_read(true).await;
    let wrapper = &result["result"]["structuredContent"];
    assert_eq!(wrapper["error"]["code"], "ATTACHMENT_HASH_MISMATCH");
    assert!(wrapper.get("data").is_none());
}

async fn small_read(bad: bool) -> Value {
    let bytes = b"review notes";
    let digest = Digest::hash(if bad { b"changed" } else { bytes });
    let hold = Uuid::new_v4();
    let mut initial = Value::Null;
    let (session, requests) = scripted_server_with(|origin| {
        let lease = lease(origin, (Uuid::new_v4(), hold), 0..12, 12, digest, "preview");
        initial = json!({"id":1,"result":{"structuredContent":{"command_outcome":"succeeded","data":lease}}});
        let mut replies = vec![Reply::Range(0, 12, bytes.to_vec())];
        replies.extend(release_replies(hold));
        replies
    }).await;
    let mut supervisor = async |_| Ok(None);
    let mut check = LiveBinding::new(None, &mut supervisor);
    let mut req = request("preview");
    let download = call(&binding("claude_container"), &check, &mut req).unwrap();
    assert!(call(&binding("claude_cli"), &check, &mut req).is_none());
    let result = download
        .deliver(&mut BoundObjects(&session, &mut check), initial, deadline())
        .await;
    let requests = requests.await.unwrap();
    assert_eq!(requests[2].path, "/v1/commands/attachment_read_release");
    assert_eq!(requests[2].body["read_hold_id"], json!(hold));
    result
}

#[tokio::test]
async fn container_attachment_large_download_pins_ranges_and_publishes_after_release() {
    let bytes = vec![0xa9; RANGE_BYTES as usize + 1];
    let size = bytes.len() as u64;
    let digest = Digest::hash(&bytes);
    let (object, hold1, hold2) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let mut initial = Value::Null;
    let (session, requests) = scripted_server_with(|origin| {
        let (reply, script) = large_range_script(origin, (object, hold1, hold2), &bytes, digest);
        initial = reply;
        script
    })
    .await;
    let workspace = Arc::new(WorkspaceSink {
        digest,
        published: Arc::new(AtomicBool::new(false)),
    });
    let source: Arc<dyn SourceCapture> = workspace.clone();
    let mut supervisor = async |_| Ok(None);
    let mut check = LiveBinding::new(Some(&source), &mut supervisor);
    let download = original_download(&check).unwrap();
    let result = download
        .deliver(&mut BoundObjects(&session, &mut check), initial, deadline())
        .await;
    let data = &result["result"]["structuredContent"]["data"];
    assert_eq!(
        data["content"],
        json!({"encoding":"file","path":"/workspace/.checklist-test","length":size,"sha256":digest})
    );
    assert!(workspace.published.load(Ordering::SeqCst));
    let requests = requests.await.unwrap();
    assert_eq!(requests[7].body["read_hold_id"], json!(hold1));
    assert_eq!(requests[2].body["object_version"], 3);
    assert_eq!(requests[2].body["offset"], RANGE_BYTES);
    assert_eq!(requests[5].body["read_hold_id"], json!(hold2));
}

fn large_range_script(
    origin: &str,
    (object, hold1, hold2): (Uuid, Uuid, Uuid),
    bytes: &[u8],
    digest: Digest,
) -> (Value, Vec<Reply>) {
    let size = bytes.len() as u64;
    let first = lease(
        origin,
        (object, hold1),
        0..RANGE_BYTES,
        size,
        digest,
        "original",
    );
    let rest = lease(
        origin,
        (object, hold2),
        RANGE_BYTES..size,
        size,
        digest,
        "original",
    );
    let mut script = vec![Reply::Range(
        0,
        size,
        bytes[..RANGE_BYTES as usize].to_vec(),
    )];
    script.extend(admission_and_success(rest));
    script.push(Reply::Range(
        RANGE_BYTES,
        size,
        bytes[RANGE_BYTES as usize..].to_vec(),
    ));
    script.extend(release_replies(hold2));
    script.extend(release_replies(hold1));
    (success(first), script)
}

pub(super) struct WorkspaceSink {
    pub(super) digest: Digest,
    pub(super) published: Arc<AtomicBool>,
}

impl SourceCapture for WorkspaceSink {
    fn attachment_file(&self, length: u64, _: Instant) -> io::Result<(LocalStream, String)> {
        #[cfg(unix)]
        let (host, workspace) = tokio::net::UnixStream::pair()?;
        #[cfg(windows)]
        let (host, workspace) = tokio::io::duplex(64 * 1024);
        tokio::spawn(verify_workspace_write(
            workspace,
            length,
            self.digest,
            self.published.clone(),
        ));
        Ok((host, "/workspace/.checklist-test".to_owned()))
    }
}

async fn verify_workspace_write(
    mut workspace: LocalStream,
    length: u64,
    digest: Digest,
    published: Arc<AtomicBool>,
) {
    let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
    let mut bytes = [0; 8192];
    let mut left = length;
    while left != 0 {
        let count = left.min(bytes.len() as u64) as usize;
        workspace.read_exact(&mut bytes[..count]).await.unwrap();
        hash.update(&bytes[..count]);
        left -= count as u64;
    }
    assert_eq!(hash.finish().as_ref(), digest.as_bytes());
    assert_eq!(workspace.read_u8().await.unwrap(), 1);
    published.store(true, Ordering::SeqCst);
    workspace.write_u8(1).await.unwrap();
}

pub(super) fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(15)
}

pub(super) fn success(data: Value) -> Value {
    json!({"id":1,"result":{"structuredContent":{"command_outcome":"succeeded","data":data}}})
}

/// The first lease of a container read of the `original` representation.
pub(super) fn original_download(
    check: &LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
) -> Option<Download> {
    call(
        &binding("claude_container"),
        check,
        &mut request("original"),
    )
}

pub(super) fn request(representation: &str) -> Value {
    json!({"method":"tools/call","params":{"name":"attachment_read","arguments":{
        "project_id":"project","attachment_id":"attachment","representation":representation
    }}})
}

pub(super) fn lease(
    origin: &str,
    (object, hold): (Uuid, Uuid),
    range: Range<u64>,
    size: u64,
    digest: Digest,
    representation: &str,
) -> Value {
    json!({
        "id":"attachment","project_id":"project","representation":representation,
        "object_id":object,"object_version":3,"sha256":digest,"size":size,
        "offset":range.start,"length":range.end-range.start,"read_hold_id":hold,
        "transfer":{"url":format!("{origin}/objects/file?signature=fixture"),
            "headers":{"range":format!("bytes={}-{}",range.start,range.end-1),"x-checklist-grant":Uuid::new_v4()}}
    })
}

pub(super) fn release_replies(hold: Uuid) -> [Reply; 2] {
    admission_and_success(json!({"read_hold_id":hold,"state":"released"}))
}

fn admission_and_success(data: Value) -> [Reply; 2] {
    let id = Uuid::new_v4();
    [
        Reply::Json("200 OK", json!({"command_id":id,"command_admission":PROOF})),
        Reply::Json(
            "200 OK",
            json!({"command_id":id,"command_outcome":"succeeded","data":data}),
        ),
    ]
}

pub(super) fn binding(scope: &str) -> BrokerBinding {
    serde_json::from_value(json!({
        "provider":"claude","binding_scope":scope,"native_installation":"fixture-machine",
        "conversation":"fixture-conversation","workspace_id":"fixture-workspace",
        "root_ref":"fixture-root","root_fingerprint":"ab".repeat(32),
        "roles":["reviewer"],"capabilities":["full"]
    }))
    .unwrap()
}

#[tokio::test]
async fn container_attachment_replays_legacy_whole_read_and_reacquires_same_version() {
    let (old, fresh, object) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let mut initial = Value::Null;
    let (session, requests) = scripted_server_with(|origin| {
        let digest = Digest::hash(b"replay");
        let mut data = lease(origin, (object, old), 0..6, 6, digest, "original");
        data.as_object_mut().unwrap().remove("transfer");
        initial = success(data);
        let live = lease(origin, (object, fresh), 0..6, 6, digest, "original");
        let mut script = Vec::from(release_replies(old));
        script.extend(admission_and_success(live));
        script.push(Reply::Range(0, 6, b"replay".to_vec()));
        script.extend(release_replies(fresh));
        script
    })
    .await;
    let mut supervisor = async |_| Ok(None);
    let mut check = LiveBinding::new(None, &mut supervisor);
    let mut request = request("original");
    request["params"]["arguments"]["command_id"] = json!(Uuid::new_v4());
    let legacy_args = request["params"]["arguments"].clone();
    let download = call(&binding("claude_container"), &check, &mut request).unwrap();
    assert_eq!(request["params"]["arguments"], legacy_args);
    assert_eq!(
        request["params"]["_meta"]["checklist/bounded-attachment-read"],
        true
    );
    let result = download
        .deliver(&mut BoundObjects(&session, &mut check), initial, deadline())
        .await;
    assert_eq!(
        result["result"]["structuredContent"]["data"]["content"]["text"],
        "replay"
    );
    let requests = requests.await.unwrap();
    assert_eq!(requests[3].body["object_version"], 3);
    assert_ne!(requests[3].body["command_id"], legacy_args["command_id"]);
    assert_eq!(requests[6].body["read_hold_id"], json!(fresh));
}

#[tokio::test]
async fn container_attachment_disconnect_releases_known_hold() {
    let (grant, object) = (Uuid::new_v4(), Uuid::new_v4());
    let (opened, pending) = tokio::sync::oneshot::channel();
    let mut initial = Value::Null;
    let (session, requests) = scripted_server_with(|origin| {
        let data = lease(
            origin,
            (object, grant),
            0..4,
            4,
            Digest::hash(b"read"),
            "original",
        );
        initial = success(data);
        let mut script = vec![Reply::HoldAfter(opened)];
        script.extend(release_replies(grant));
        script
    })
    .await;
    {
        let mut supervisor = async |_| Ok(None);
        let mut check = LiveBinding::new(None, &mut supervisor);
        let download = original_download(&check).unwrap();
        let mut objects = BoundObjects(&session, &mut check);
        tokio::select! {
            _seen = pending => _seen.unwrap(),
            _ = download.deliver(&mut objects, initial, deadline()) => panic!("unexpected reply"),
        }
    }
    let receipts = requests.await.unwrap();
    assert_eq!(receipts[2].body["read_hold_id"], json!(grant));
}
