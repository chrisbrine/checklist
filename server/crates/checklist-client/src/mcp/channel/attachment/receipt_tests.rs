//! CL-609: a valid read without object_version must not surface as an empty
//! ATTACHMENT_LEASE_MISMATCH, and every genuine mismatch names its check.
use super::{
    BoundObjects, LiveBinding, call,
    tests::{binding, deadline, lease, release_replies, request},
};
use crate::commands::{
    Digest, Session,
    mcp::{
        Mcp,
        tests::upload_retry::{PROOF, Reply, scripted_server_with},
    },
};
use checklist_client_transport::command::COMMAND_ADMISSION;
use serde_json::{Value, json};
use uuid::Uuid;

const SIZE: u64 = 5247;

/// The lease exactly as the server projects it for a ranged agent read: the
/// attachment metadata is flattened in, the uploader is another session, and a
/// full-length range carries the whole-object digest as its chunk digest.
fn server_lease(origin: &str, (object, hold): (Uuid, Uuid), digest: Digest) -> Value {
    let mut data = lease(origin, (object, hold), 0..SIZE, SIZE, digest, "original");
    let fields = json!({"artifact_id":"attachment","author":Uuid::new_v4(),"availability":"available",
        "description":"","keep_original":false,"mode":"managed","name":"report.md","origin":"worker",
        "revision":1,"task_id":Uuid::new_v4(),"unlinked":false,"object_version":1,
        "next_offset":SIZE,"eof":true,"chunk_sha256":digest,
        "read_hold_expires_at":"2030-01-01T00:00:00Z"});
    data.as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    data
}

/// The server stored the lease receipt but could not sign its transfer.
fn unavailable_projection(command: Uuid) -> Value {
    json!({"jsonrpc":"2.0","id":1,"result":{"isError":true,"structuredContent":{
        "command_id":command,"command_outcome":"unknown",
        "error":{"code":"RECEIPT_UNAVAILABLE","http_status":503,"details":{
            "replayable":true,"receipt_stored":true,"cause":"OBJECT_WORK_BUSY"}}}}})
}

fn rpc_success(command: Uuid, data: Value) -> Value {
    json!({"jsonrpc":"2.0","id":1,"result":{"structuredContent":{
        "command_id":command,"command_outcome":"succeeded","data":data}}})
}

fn exact_range_request(command: Uuid) -> Value {
    let mut req = request("original");
    req["jsonrpc"] = json!("2.0");
    req["id"] = json!(1);
    req["params"]["arguments"]["offset"] = json!(0);
    req["params"]["arguments"]["length"] = json!(SIZE);
    req["params"]["arguments"]["command_id"] = json!(command);
    req["params"]["_meta"] = json!({COMMAND_ADMISSION:PROOF});
    req
}

async fn read_through_broker(session: &Session, command: Uuid) -> Value {
    let mut supervisor = async |_| Ok(None);
    let mut check = LiveBinding::new(None, &mut supervisor);
    let mut req = exact_range_request(command);
    let download = call(&binding("claude_container"), &check, &mut req).unwrap();
    let mut mcp = Mcp::new(session.clone());
    let until = deadline();
    let reply = mcp
        .finish_write(
            &json!(1),
            &req["params"],
            command,
            (Some(until), false),
            &mut check,
        )
        .await
        .unwrap();
    download
        .deliver(&mut BoundObjects(session, &mut check), reply, until)
        .await
}

#[tokio::test]
async fn exact_range_read_without_version_replays_an_unavailable_projection() {
    let bytes: Vec<u8> = (0..SIZE).map(|i| b'a' + (i % 26) as u8).collect();
    let digest = Digest::hash(&bytes);
    let (command, object, hold) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let (session, requests) = scripted_server_with(|origin| {
        let mut script = vec![
            Reply::Json("200 OK", unavailable_projection(command)),
            Reply::Json(
                "200 OK",
                rpc_success(command, server_lease(origin, (object, hold), digest)),
            ),
            Reply::Range(0, SIZE, bytes.clone()),
        ];
        script.extend(release_replies(hold));
        script
    })
    .await;
    let result = read_through_broker(&session, command).await;
    let data = &result["result"]["structuredContent"]["data"];
    assert_eq!(result["result"]["isError"], false, "{result}");
    assert_eq!(data["content"]["length"], SIZE);
    assert_eq!(data["content"]["sha256"], json!(digest));
    assert_eq!(
        (data["offset"].clone(), data["eof"].clone()),
        (json!(0), json!(true))
    );
    let requests = requests.await.unwrap();
    assert_eq!(requests.len(), 5);
    for replay in &requests[..2] {
        assert_eq!(replay.path, "/mcp");
        assert_eq!(
            replay.body["params"]["arguments"]["command_id"],
            json!(command)
        );
        assert!(
            replay.body["params"]["arguments"]
                .get("object_version")
                .is_none()
        );
    }
    assert_eq!(requests[4].body["read_hold_id"], json!(hold));
}

#[tokio::test]
async fn a_replayable_signing_refusal_reaches_the_caller_intact() {
    let command = Uuid::new_v4();
    let (session, requests) = scripted_server_with(|_| {
        (0..3)
            .map(|_| Reply::Json("200 OK", unavailable_projection(command)))
            .collect()
    })
    .await;
    let result = read_through_broker(&session, command).await;
    let content = &result["result"]["structuredContent"];
    assert_eq!(content["error"]["code"], "RECEIPT_UNAVAILABLE");
    assert_eq!(content["command_id"], json!(command));
    assert_eq!(requests.await.unwrap().len(), 3, "two bounded replays");
}

async fn mismatch_details(edit: impl FnOnce(&mut Value)) -> Value {
    let hold = Uuid::new_v4();
    let mut initial = Value::Null;
    let (session, requests) = scripted_server_with(|origin| {
        let mut data = server_lease(origin, (Uuid::new_v4(), hold), Digest::hash(b"x"));
        edit(&mut data);
        initial = rpc_success(Uuid::new_v4(), data);
        Vec::from(release_replies(hold))
    })
    .await;
    let mut supervisor = async |_| Ok(None);
    let mut check = LiveBinding::new(None, &mut supervisor);
    let mut req = exact_range_request(Uuid::new_v4());
    let download = call(&binding("claude_container"), &check, &mut req).unwrap();
    let result = download
        .deliver(&mut BoundObjects(&session, &mut check), initial, deadline())
        .await;
    assert_eq!(requests.await.unwrap()[1].body["read_hold_id"], json!(hold));
    let error = &result["result"]["structuredContent"]["error"];
    assert_eq!(error["code"], "ATTACHMENT_LEASE_MISMATCH");
    error["details"].clone()
}

#[tokio::test]
async fn genuine_lease_mismatches_name_the_failed_check() {
    let other = mismatch_details(|data| data["id"] = json!("other-attachment")).await;
    assert_eq!(other["check"], "request");
    assert_eq!(other["field"], "id");
    assert_eq!(
        (other["expected"].clone(), other["got"].clone()),
        (json!("attachment"), json!("other-attachment"))
    );
    let long = mismatch_details(|data| data["length"] = json!(SIZE + 1)).await;
    assert_eq!(
        (long["check"].clone(), long["field"].clone()),
        (json!("bounds"), json!("length"))
    );
    assert_eq!(long["got"], SIZE + 1);
    let shape = mismatch_details(|data| data["sha256"] = json!("not-a-digest")).await;
    assert_eq!(shape["check"], "lease_shape");
    for details in [other, long, shape] {
        assert!(details["lease_command_id"].is_string(), "{details}");
    }
}
