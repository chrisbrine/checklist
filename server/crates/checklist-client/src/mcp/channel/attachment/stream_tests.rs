use super::{
    BoundObjects, LiveBinding, call,
    tests::{
        RANGE_BYTES, WorkspaceSink, binding, deadline, lease, release_replies, request, success,
    },
};
use crate::commands::{
    Digest, Session,
    mcp::{
        channel::SourceCapture,
        tests::upload_retry::{Reply, scripted_server_with},
    },
};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use uuid::Uuid;

async fn deliver_ranged(session: &Session, initial: Value, offset: u64, length: u64) -> Value {
    let mut supervisor = async |_| Ok(None);
    let mut check = LiveBinding::new(None, &mut supervisor);
    let mut req = request("original");
    req["params"]["arguments"]["offset"] = json!(offset);
    req["params"]["arguments"]["length"] = json!(length);
    let download = call(&binding("claude_container"), &check, &mut req).unwrap();
    download
        .deliver(&mut BoundObjects(session, &mut check), initial, deadline())
        .await
}

#[tokio::test]
async fn container_attachment_ranged_read_with_chunk_sha256_reads_only_slice() {
    let slice = b"slice-of-734mb-archive";
    let huge_size = 734 * 1024 * 1024u64;
    let offset = 100 * 1024 * 1024u64;
    let object = Uuid::new_v4();
    for bad_chunk in [false, true] {
        check_slice(slice, huge_size, offset, object, bad_chunk).await;
    }
}

async fn check_slice(slice: &[u8], huge_size: u64, offset: u64, object: Uuid, bad_chunk: bool) {
    let hold = Uuid::new_v4();
    let expected_chunk = Digest::hash(if bad_chunk { b"tampered" } else { slice });
    let mut initial = Value::Null;
    let (session, requests) = scripted_server_with(|origin| {
        let mut data = lease(
            origin,
            (object, hold),
            offset..offset + slice.len() as u64,
            huge_size,
            Digest::hash(b"whole-archive-placeholder"),
            "original",
        );
        data["chunk_sha256"] = json!(expected_chunk);
        initial = success(data);
        let mut script = vec![Reply::Range(offset, huge_size, slice.to_vec())];
        script.extend(release_replies(hold));
        script
    })
    .await;
    let result = deliver_ranged(&session, initial, offset, slice.len() as u64).await;
    assert_eq!(requests.await.unwrap().len(), 3);
    let content = &result["result"]["structuredContent"];
    if bad_chunk {
        assert_eq!(content["error"]["code"], "ATTACHMENT_HASH_MISMATCH");
    } else {
        assert_eq!(content["data"]["content"]["text"], "slice-of-734mb-archive");
        assert_eq!(content["data"]["offset"], offset);
        assert_eq!(content["data"]["length"], slice.len());
        assert!(content["data"].get("chunk_sha256").is_none());
    }
}

#[tokio::test]
async fn container_attachment_whole_stream_downloads_large_file_in_one_get() {
    let bytes = vec![0x5a; RANGE_BYTES as usize + 128];
    let size = bytes.len() as u64;
    let digest = Digest::hash(&bytes);
    let (object, hold) = (Uuid::new_v4(), Uuid::new_v4());
    let mut initial = Value::Null;
    let (session, requests) = scripted_server_with(|origin| {
        let mut data = lease(origin, (object, hold), 0..size, size, digest, "original");
        data["transfer"]["headers"]
            .as_object_mut()
            .unwrap()
            .remove("range");
        data["chunk_sha256"] = json!(digest);
        initial = success(data);
        let mut script = vec![Reply::Whole(bytes.clone())];
        script.extend(release_replies(hold));
        script
    })
    .await;
    let published = Arc::new(AtomicBool::new(false));
    let source: Arc<dyn SourceCapture> = Arc::new(WorkspaceSink {
        digest,
        published: published.clone(),
    });
    let mut supervisor = async |_| Ok(None);
    let mut check = LiveBinding::new(Some(&source), &mut supervisor);
    let mut req = request("original");
    let download = call(&binding("claude_container"), &check, &mut req).unwrap();
    assert_eq!(
        req["params"]["_meta"]["checklist/stream-attachment-read"],
        true
    );
    let result = download
        .deliver(&mut BoundObjects(&session, &mut check), initial, deadline())
        .await;
    let data = &result["result"]["structuredContent"]["data"];
    assert_eq!(data["content"]["encoding"], "file");
    assert_eq!(data["content"]["length"], size);
    assert_eq!(data["content"]["sha256"], json!(digest));
    assert!(published.load(Ordering::SeqCst));
    assert_eq!(requests.await.unwrap().len(), 3);
}

#[tokio::test]
async fn container_attachment_rejects_malformed_chunk_sha256_and_wrong_status() {
    let (object, hold1, hold2) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let (mut bad_lease, mut wrong_status) = (Value::Null, Value::Null);
    let (session, requests) = scripted_server_with(|origin| {
        let whole_hash = Digest::hash(b"0123456789abcdef");
        let mut malformed = lease(origin, (object, hold1), 0..4, 16, whole_hash, "original");
        malformed["chunk_sha256"] = json!("not-a-digest");
        bad_lease = success(malformed);
        let mut ranged = lease(origin, (object, hold2), 0..4, 16, whole_hash, "original");
        ranged["chunk_sha256"] = json!(Digest::hash(b"0123"));
        wrong_status = success(ranged);
        let mut script = Vec::from(release_replies(hold1));
        script.push(Reply::Json("200 OK", json!({"unexpected": true})));
        script.extend(release_replies(hold2));
        script
    })
    .await;
    let r1 = deliver_ranged(&session, bad_lease, 0, 4).await;
    assert_eq!(
        r1["result"]["structuredContent"]["error"]["code"],
        "ATTACHMENT_LEASE_MISMATCH"
    );
    let r2 = deliver_ranged(&session, wrong_status, 0, 4).await;
    assert_eq!(
        r2["result"]["structuredContent"]["error"]["code"],
        "ATTACHMENT_TRANSFER_FAILED"
    );
    let requests = requests.await.unwrap();
    assert_eq!(requests[1].body["read_hold_id"], json!(hold1));
    assert_eq!(requests[4].body["read_hold_id"], json!(hold2));
}
