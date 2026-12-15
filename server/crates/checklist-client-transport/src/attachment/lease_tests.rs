use super::{Lease, RANGE_BYTES, unsigned_reason};
use crate::attachment::{Download, refusal::LEASE_MISMATCH};
use checklist_domain::identity::Digest;
use serde_json::{Map, Value, json};
use uuid::Uuid;

fn call(representation: &str, version: Option<i64>) -> Download {
    Download {
        project: "project".into(),
        attachment: "attachment".into(),
        representation: representation.into(),
        version,
        whole: false,
    }
}

fn data(range: (u64, u64), size: u64) -> Value {
    json!({"id":"attachment","project_id":"project","representation":"original",
        "object_id":Uuid::new_v4(),"object_version":1,"size":size,"offset":range.0,
        "length":range.1,"sha256":Digest::hash(b"x"),
        "transfer":{"headers":{"range":"bytes=0-0","x-checklist-grant":"secret-grant"}}})
}

fn refusal(data: &Value, call: &Download) -> Value {
    let refusal = Lease::parse(data, call).err().expect("lease refused");
    assert_eq!(refusal.code, LEASE_MISMATCH);
    refusal.details
}

#[test]
fn full_length_range_without_version_parses_for_original_and_preview() {
    let lease = data((0, 5247), 5247);
    for representation in ["original", "preview"] {
        assert!(Lease::parse(&lease, &call(representation, None)).is_ok());
    }
    assert!(Lease::parse(&lease, &call("original", Some(1))).is_ok());
}

#[test]
fn each_request_check_names_its_field_and_values() {
    let lease = data((0, 10), 10);
    let version = refusal(&lease, &call("original", Some(2)));
    assert_eq!(
        version,
        json!({"check":"request","field":"object_version","expected":2,"got":1})
    );
    let mut preview = lease.clone();
    preview["representation"] = json!("preview");
    let fallback = refusal(&preview, &call("original", None));
    assert_eq!(
        (fallback["field"].clone(), fallback["got"].clone()),
        (json!("representation"), json!("preview"))
    );
    let mut foreign = lease.clone();
    foreign["project_id"] = json!("other");
    assert_eq!(
        refusal(&foreign, &call("original", None))["field"],
        "project_id"
    );
    let mut nil = lease;
    nil["object_id"] = json!(Uuid::nil());
    assert_eq!(refusal(&nil, &call("original", None))["problem"], "nil");
}

#[test]
fn bounds_name_the_exceeded_limit() {
    let over = refusal(
        &data((0, RANGE_BYTES + 1), RANGE_BYTES + 2),
        &call("original", None),
    );
    assert_eq!(
        over,
        json!({"check":"bounds","field":"length",
        "expected":{"max":RANGE_BYTES},"got":RANGE_BYTES + 1})
    );
    let past = refusal(&data((11, 0), 10), &call("original", None));
    assert_eq!(
        (past["field"].clone(), past["got"].clone()),
        (json!("offset"), json!(11))
    );
    let empty = refusal(&data((0, 0), 10), &call("original", None));
    assert_eq!(empty["expected"], json!({"min":1}));
}

#[test]
fn a_later_lease_names_the_first_differing_object_field() {
    let first = data((0, 10), 10);
    let mut other = first.clone();
    other["sha256"] = json!(Digest::hash(b"y"));
    let (first, other) = (
        Lease::parse(&first, &call("original", None)).unwrap(),
        Lease::parse(&other, &call("original", None)).unwrap(),
    );
    assert!(first.check_same_object(&first).is_ok());
    let details = first.check_same_object(&other).err().unwrap().details;
    assert_eq!(
        (details["check"].clone(), details["field"].clone()),
        (json!("same_object"), json!("sha256"))
    );
}

#[test]
fn header_mismatch_reports_names_and_range_but_never_the_grant() {
    let lease = Lease::parse(&data((0, 10), 10), &call("original", None)).unwrap();
    let mut fields = Map::new();
    fields.insert("range".into(), json!("bytes=0-3"));
    fields.insert("x-checklist-grant".into(), json!("secret-grant"));
    let details = lease
        .check_headers(&fields, true, "bytes=0-9")
        .err()
        .unwrap()
        .details;
    assert_eq!(details["field"], "transfer.headers");
    assert_eq!(details["expected"]["range"], "bytes=0-9");
    assert_eq!(details["got"]["range"], "bytes=0-3");
    assert!(!details.to_string().contains("secret-grant"));
}

#[test]
fn an_unsigned_lease_names_the_service_reason() {
    let mut lease = data((0, 1), 1);
    assert!(unsigned_reason(&lease).is_ok());
    lease["transfer_unavailable"] = json!({"reason":"read_hold_closed"});
    let refused = unsigned_reason(&lease).unwrap_err();
    assert_eq!(refused.code, LEASE_MISMATCH);
    assert_eq!(
        refused.details,
        json!({"check":"transfer","field":"transfer","problem":"read_hold_closed"})
    );
}

struct MockBroker {
    client: reqwest::Client,
    release: std::result::Result<Value, crate::Error>,
}

struct MockCleanup;
impl crate::attachment::HoldRelease for MockCleanup {
    async fn release(&self, _: Value) -> std::result::Result<Value, crate::Error> {
        Ok(json!({}))
    }
}

impl crate::attachment::Broker for MockBroker {
    type Cleanup = MockCleanup;
    fn cleanup(&self) -> Self::Cleanup {
        MockCleanup
    }
    fn object_client(&self) -> &reqwest::Client {
        &self.client
    }
    fn permits_fixture_url(&self, _: &reqwest::Url) -> bool {
        true
    }
    async fn verify(&mut self) -> std::result::Result<(), crate::Error> {
        Ok(())
    }
    async fn command(
        &mut self,
        _: &'static str,
        _: Value,
    ) -> std::result::Result<Value, crate::Error> {
        self.release.clone()
    }
    async fn admit(&mut self) -> std::result::Result<crate::command::Admission, crate::Error> {
        Err(crate::Error::Network)
    }
    async fn admitted_command(
        &mut self,
        _: &'static str,
        _: &Value,
        _: &crate::command::Admission,
    ) -> std::result::Result<Value, crate::Error> {
        Err(crate::Error::Network)
    }
    fn file(
        &self,
        _: u64,
        _: tokio::time::Instant,
    ) -> std::io::Result<(tokio::net::UnixStream, String)> {
        Err(std::io::Error::other("unused"))
    }
    fn verify_workspace(&self) -> std::io::Result<()> {
        Ok(())
    }
}

async fn run_delivery(
    raw: Option<&'static [u8]>,
    release: impl FnOnce(Uuid) -> std::result::Result<Value, crate::Error>,
) -> (Uuid, String, Value) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let server = match raw {
        Some(bytes) => Some(tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0_u8; 2048];
            let _ = socket.read(&mut buf).await;
            let _ = socket.write_all(bytes).await;
        })),
        None => {
            drop(listener);
            None
        }
    };
    let (lease_cmd, hold, grant) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4().to_string());
    let reply = json!({"jsonrpc":"2.0","id":7,"result":{"isError":false,"structuredContent":{
    "command_id":lease_cmd,"command_outcome":"succeeded","data":{
        "id":"attachment","project_id":"project","representation":"original",
        "object_id":Uuid::new_v4(),"object_version":1,"size":5,"offset":0,"length":5,
        "sha256":Digest::hash(b"hello"),"read_hold_id":hold,
        "transfer":{"url":format!("{origin}/k?X-Amz-Signature=top-secret-sig-123"),
            "headers":{"range":"bytes=0-4","x-checklist-grant":grant}}
    }}}});
    let client = crate::http::server_client(&crate::health::Trust::Platform, false, None).unwrap();
    let mut broker = MockBroker {
        client,
        release: release(hold),
    };
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
    let out = call("original", None)
        .deliver(&mut broker, reply, deadline)
        .await;
    if let Some(task) = server {
        task.await.unwrap();
    }
    (lease_cmd, grant, out)
}

fn release_ok(hold: Uuid) -> std::result::Result<Value, crate::Error> {
    Ok(json!({"command_outcome":"succeeded","data":{"read_hold_id":hold}}))
}

type TransferCase<'a> = (Option<&'a [u8]>, &'a str, &'a str, Option<u16>);

#[tokio::test]
async fn transfer_failure_includes_lease_command_id_and_non_secret_classification() {
    let cases: &[TransferCase<'_>] = &[
        (
            Some(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"),
            "response_status", "http_status", Some(503),
        ),
        (
            Some(b"HTTP/1.1 206 Partial Content\r\nContent-Length: 99\r\nContent-Range: bytes 0-4/5\r\nConnection: close\r\n\r\nhello"),
            "response_headers", "content_length_mismatch", Some(206),
        ),
        (
            Some(b"HTTP/1.1 206 Partial Content\r\nContent-Length: 5\r\nContent-Range: bytes 0-4/5\r\nConnection: close\r\n\r\nhi"),
            "body_read", "decode", Some(206),
        ),
        (None, "request", "network", None),
    ];
    for &(raw, stage, kind, status) in cases {
        let (lease_cmd, grant, out) = run_delivery(raw, release_ok).await;
        let error = &out["result"]["structuredContent"]["error"];
        assert_eq!(error["code"], "ATTACHMENT_TRANSFER_FAILED", "{out}");
        let d = &error["details"];
        assert_eq!(
            (&d["lease_command_id"], &d["stage"], &d["transport_kind"]),
            (&json!(lease_cmd), &json!(stage), &json!(kind))
        );
        assert_eq!(
            d.get("http_status").and_then(Value::as_u64),
            status.map(u64::from)
        );
        let wire = out.to_string();
        assert!(
            !wire.contains("top-secret-sig-123")
                && !wire.contains("X-Amz-Signature")
                && !wire.contains(&grant)
        );
    }
}

#[tokio::test]
async fn hold_release_failure_includes_lease_command_id_and_sanitized_classification() {
    let ok = Some(b"HTTP/1.1 206 Partial Content\r\nContent-Length: 5\r\nContent-Range: bytes 0-4/5\r\nConnection: close\r\n\r\nhello".as_slice());
    let (cmd, _, out) = run_delivery(ok, |_| {
        Err(crate::Error::Http(reqwest::StatusCode::SERVICE_UNAVAILABLE))
    })
    .await;
    let d = &out["result"]["structuredContent"]["error"]["details"];
    assert_eq!(
        out["result"]["structuredContent"]["error"]["code"],
        "ATTACHMENT_HOLD_RELEASE_FAILED"
    );
    assert_eq!(d["lease_command_id"], json!(cmd));
    assert_eq!(d["stage"], "hold_release");
    assert_eq!(d["transport_kind"], "http_status");
    assert_eq!(d["http_status"], 503);

    let (cmd, _, out) = run_delivery(ok, |_| Ok(json!({
        "command_outcome":"unknown",
        "error":{"code":"STORE_UNAVAILABLE","http_status":503,"message":"https://secret.invalid?token=never-echo"}
    }))).await;
    let d = &out["result"]["structuredContent"]["error"]["details"];
    assert_eq!(d["lease_command_id"], json!(cmd));
    assert_eq!(d["transport_kind"], "server_refusal");
    assert_eq!(d["error_code"], "STORE_UNAVAILABLE");
    assert_eq!(d["http_status"], 503);
    assert_eq!(d["command_outcome"], "unknown");
    assert!(!out.to_string().contains("never-echo"));
}
