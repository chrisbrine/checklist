//! Shared mock server and enrolled `SharedEnrollment` driver for source-operation integration tests.

use checklist_client::commands::{
    Attestor, BrokerBinding, Digest, FRAME_BYTES, Installation, Machine, Server, encode_secret,
    mcp::channel::{
        BrokerIo, Disposition, SharedEnrollment, SourceCapture, StagedFile, decode_frame,
        dispatch_acknowledgment, read_frame, write_frame,
    },
};
use serde_json::{Value, json};
use std::{
    fs::File,
    io,
    sync::{Arc, Mutex, mpsc},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, duplex, split},
    net::TcpListener,
    time::{Instant, timeout},
};
use uuid::Uuid;

pub(crate) const ATTEMPT: Uuid = uuid::uuid!("42d2043a-895a-4976-8d60-b0811409e105");
const ARCHIVE: &[u8] = include_bytes!("../../src/mcp/channel/source_upload/archive.fixture");

pub(crate) type Handler = Box<dyn FnOnce(&HttpReq) -> (&'static str, Value) + Send>;

pub(crate) struct HttpReq {
    pub(crate) path: String,
    pub(crate) headers: String,
}

pub(crate) enum MockReply {
    Json(&'static str, Value),
    Check(Handler),
}

pub(crate) struct MockHost {
    warnings: bool,
    gates: Mutex<Vec<Option<mpsc::Receiver<()>>>>,
}

impl MockHost {
    pub(crate) fn new(warnings: bool, gates: Vec<Option<mpsc::Receiver<()>>>) -> Self {
        Self {
            warnings,
            gates: Mutex::new(gates),
        }
    }

    fn take_gate(&self) -> Option<mpsc::Receiver<()>> {
        let mut gates = self.gates.lock().unwrap();
        if gates.is_empty() {
            None
        } else {
            gates.remove(0)
        }
    }
}

impl SourceCapture for MockHost {
    fn stage(&self, _: &[String], _: Instant) -> io::Result<(StagedFile, Value)> {
        if let Some(rx) = self.take_gate() {
            rx.recv_timeout(Duration::from_secs(5)).unwrap();
        }
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/mcp/channel/source_upload/archive.fixture"
        );
        let mut details = json!({"bytes": ARCHIVE.len(), "archive_sha256": Digest::hash(ARCHIVE)});
        if self.warnings {
            details["warnings"] = json!([{"code": "ACCIDENTAL_TICKET_OUTPUT", "path": "notes.md"}]);
        }
        Ok((File::open(path)?.into(), details))
    }

    fn sign(&self, _: &str, _: Uuid, _: &str, report: Value) -> io::Result<Value> {
        Ok(json!({"report": report, "signature": "sig", "expires_at": "2099-01-01T00:00:00Z"}))
    }
}

pub(crate) struct FixtureIds {
    pub(crate) server_id: Uuid,
    pub(crate) incarnation: Uuid,
    pub(crate) reg: Uuid,
    pub(crate) res: Uuid,
    pub(crate) commit: Uuid,
    pub(crate) upload: Uuid,
    pub(crate) object: Value,
}

impl FixtureIds {
    pub(crate) fn new() -> Self {
        let [server_id, incarnation, reg, res, commit, upload] =
            std::array::from_fn(|_| Uuid::new_v4());
        Self {
            server_id,
            incarnation,
            reg,
            res,
            commit,
            upload,
            object: json!({
                "state": "published", "object_id": Uuid::new_v4(), "object_version": 1,
                "size": ARCHIVE.len(), "sha256": Digest::hash(ARCHIVE),
            }),
        }
    }

    pub(crate) fn challenge(
        &self,
        origin: &str,
        purpose: &str,
        method: &str,
        issuer: &str,
    ) -> MockReply {
        MockReply::Json(
            "200 OK",
            json!({"data": {
                "v": 1, "purpose": purpose, "server_id": self.server_id,
                "incarnation": self.incarnation, "origin": origin, "issuer_id": issuer,
                "issuer_generation": "1", "challenge_id": Uuid::new_v4(),
                "challenge_nonce": encode_secret(&[2; 32]), "expires_at": "2099-01-01T00:00:00Z",
                "method": method, "project_id": null, "command_id": Uuid::nil(),
                "payload_sha256": Digest::hash(b"payload"),
            }}),
        )
    }

    pub(crate) fn enroll_replies(&self, origin: &str, ttl: u64, tok_byte: u8) -> [MockReply; 2] {
        let (_, creds) = agent_creds(tok_byte, ttl);
        [
            self.challenge(
                origin,
                "agent_enroll",
                "POST /v1/auth/agents/enroll",
                "fixture-machine",
            ),
            MockReply::Json("200 OK", creds),
        ]
    }

    pub(crate) fn capture_start(&self) -> [MockReply; 5] {
        [
            ticket_reply(),
            admit_reply(self.reg),
            admit_reply(self.res),
            MockReply::Json("200 OK", self.reserve_recovered()),
            admit_reply(self.commit),
        ]
    }

    pub(crate) fn async_capture_replies(&self, capture_id: &str) -> Vec<MockReply> {
        vec![
            ticket_reply(),
            admit_reply(self.reg),
            ticket_reply(),
            admit_reply(self.res),
            MockReply::Json("200 OK", self.reserve_recovered()),
            admit_reply(self.commit),
            self.published(),
            applied_receipt(self.reg, capture_id, true),
        ]
    }

    pub(crate) fn reserve_recovered(&self) -> Value {
        let mut reserved = self.object.clone();
        reserved["state"] = json!("reserved");
        reserved["staged_recovery"] = json!(true);
        reserved["upload_id"] = json!(self.upload);
        json!({"command_id": self.res, "command_outcome": "succeeded", "data": reserved})
    }

    pub(crate) fn published(&self) -> MockReply {
        MockReply::Json(
            "200 OK",
            json!({"command_id": self.commit, "command_outcome": "succeeded", "data": self.object}),
        )
    }
}

pub(crate) fn agent_creds(tok_byte: u8, ttl: u64) -> (String, Value) {
    let secret = encode_secret(&[tok_byte; 32]);
    let access = format!("agent.access.{}.{secret}", Uuid::new_v4());
    let refresh = format!("agent.refresh.{}.{secret}", Uuid::new_v4());
    let body = json!({"data": {
        "issuer_id": "agent-1", "issuer_generation": "1", "audience": "agent",
        "access_token": access, "refresh_token": refresh, "expires_in": ttl,
    }});
    (access, body)
}

pub(crate) fn ticket_reply() -> MockReply {
    MockReply::Json(
        "200 OK",
        json!({"data": {
            "id": "task", "project_id": "project", "active_attempt_id": ATTEMPT, "revision": 1,
            "source_attempt": {
                "id": ATTEMPT, "project_id": "project",
                "workspace_id": "fixture-workspace", "workspace_project_id": "project",
            },
        }}),
    )
}

pub(crate) fn admit_reply(command: Uuid) -> MockReply {
    MockReply::Json(
        "200 OK",
        json!({"command_id": command, "command_admission": "fixture-proof"}),
    )
}

pub(crate) fn applied_receipt(command: Uuid, capture_id: &str, with_method: bool) -> MockReply {
    let mut body = json!({
        "command_id": command, "command_outcome": "succeeded",
        "data": {"capture_id": capture_id, "sha256": "ab".repeat(32)},
    });
    if with_method {
        body["reconciliation"] = json!({"method": "source_capture_register", "outcome": "applied"});
    }
    MockReply::Json("200 OK", body)
}

pub(crate) fn catalog_reply() -> MockReply {
    MockReply::Json(
        "200 OK",
        json!({"jsonrpc": "2.0", "id": "checklist-catalog", "result": {"tools": [
            {"name": "operation_wait", "annotations": {"readOnlyHint": true}, "inputSchema": {"properties": {}}},
            {"name": "operation_get", "annotations": {"readOnlyHint": true}, "inputSchema": {"properties": {}}},
        ]}}),
    )
}

pub(crate) fn mcp_err(code: &str) -> MockReply {
    let data = json!({"error": {"code": code, "details": {}}});
    MockReply::Json(
        "200 OK",
        json!({"jsonrpc": "2.0", "id": 1, "result": {
            "isError": true,
            "content": [{"type": "text", "text": data.to_string()}],
            "structuredContent": data,
        }}),
    )
}

pub(crate) fn test_binding() -> BrokerBinding {
    serde_json::from_value(json!({
        "provider": "codex", "native_installation": "fixture-machine",
        "conversation": "fixture-conv", "workspace_id": "fixture-workspace",
        "root_ref": "fixture-root", "root_fingerprint": "ab".repeat(32),
        "binding_scope": "codex_container", "roles": ["worker"],
        "capabilities": ["work_submit", "attachment_add", "task_get"],
    }))
    .unwrap()
}

fn test_machine(origin: &str, ids: &FixtureIds) -> Machine {
    let key = Attestor::generate_key().unwrap();
    let secret = encode_secret(&[1; 32]);
    let server = Server::loopback_fixture(origin.parse().unwrap()).unwrap();
    Machine::resume(
        server,
        origin,
        Installation {
            server_id: ids.server_id,
            incarnation: ids.incarnation,
        },
        Attestor::from_pkcs8(&key).unwrap(),
        json!({
            "issuer_id": "fixture-machine", "issuer_generation": "1", "audience": "machine",
            "access_token": format!("machine.access.{}.{secret}", Uuid::new_v4()),
            "refresh_token": format!("machine.refresh.{}.{secret}", Uuid::new_v4()),
            "expires_in": 600,
        }),
    )
    .unwrap()
}

pub(crate) async fn start_mock(
    build: impl FnOnce(&str) -> Vec<MockReply>,
) -> (String, tokio::task::JoinHandle<Vec<HttpReq>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let replies = build(&origin);
    let task = tokio::spawn(async move {
        let mut reqs = Vec::new();
        for reply in replies {
            let (sock, _) = timeout(Duration::from_secs(5), listener.accept())
                .await
                .unwrap()
                .unwrap();
            let mut stream = BufReader::new(sock);
            let req = read_http(&mut stream).await;
            serve_one(reply, stream, &req).await;
            reqs.push(req);
        }
        reqs
    });
    (origin, task)
}

async fn serve_one(reply: MockReply, mut stream: BufReader<tokio::net::TcpStream>, req: &HttpReq) {
    match reply {
        MockReply::Json(s, b) => write_http(stream.get_mut(), s, &b).await,
        MockReply::Check(f) => {
            let (s, b) = f(req);
            write_http(stream.get_mut(), s, &b).await;
        }
    }
}

pub(crate) async fn read_http(stream: &mut BufReader<tokio::net::TcpStream>) -> HttpReq {
    let mut head = String::new();
    loop {
        let n = head.len();
        assert_ne!(stream.read_line(&mut head).await.unwrap(), 0);
        if &head[n..] == "\r\n" {
            break;
        }
    }
    let path = head.split_ascii_whitespace().nth(1).unwrap().to_owned();
    let headers = head.to_ascii_lowercase();
    let len = headers
        .lines()
        .find_map(|l| l.strip_prefix("content-length: "))
        .map_or(0, |n| n.parse().unwrap());
    let mut buf = vec![0; len];
    stream.read_exact(&mut buf).await.unwrap();
    HttpReq { path, headers }
}

pub(crate) async fn write_http(sock: &mut tokio::net::TcpStream, status: &str, body: &Value) {
    let wire = body.to_string();
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{wire}",
        wire.len()
    );
    sock.write_all(head.as_bytes()).await.unwrap();
}

pub(crate) async fn call_shared(
    machine: &mut Machine,
    session: &mut SharedEnrollment,
    request: Value,
    budget: Duration,
) -> Value {
    let (broker, shim) = duplex(4096);
    let mut shim = BufReader::new(shim);
    let run = async move {
        let (reader, mut writer) = split(broker);
        let mut reader = BufReader::new(reader);
        let mut io = BrokerIo::new(&mut reader, &mut writer);
        session
            .exchange(
                machine,
                &mut io,
                async |_| Ok(None),
                request,
                Instant::now() + budget,
            )
            .await
    };
    let ack = async {
        if let Some(frame) = read_frame(&mut shim, FRAME_BYTES).await.unwrap() {
            let notice = decode_frame(&frame).unwrap();
            let cmd = serde_json::from_value(notice["dispatch_command_id"].clone()).unwrap();
            write_frame(&mut shim, &dispatch_acknowledgment(&notice["id"], cmd))
                .await
                .unwrap();
        }
    };
    let (reply, ()) = tokio::join!(run, ack);
    let (reply, disposition) = reply.unwrap().unwrap();
    assert!(disposition == Disposition::Continue);
    reply
}

pub(crate) fn capture_call() -> Value {
    json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
        "name": "work_source_capture",
        "arguments": {
            "project_id": "project", "task_id": "task",
            "attempt_id": ATTEMPT, "ticket_revision": 1, "attempt_revision": 1,
        },
    }})
}

pub(crate) fn accepted_op_id(reply: &Value) -> Uuid {
    serde_json::from_value(reply["result"]["structuredContent"]["operation_id"].clone()).unwrap()
}

pub(crate) async fn enroll_session(
    origin: &str,
    ids: &FixtureIds,
    warnings: bool,
    gates: Vec<Option<mpsc::Receiver<()>>>,
) -> (Machine, SharedEnrollment) {
    let machine = test_machine(origin, ids);
    let mut verify = async |_| Ok(None);
    let src: Arc<dyn SourceCapture> = Arc::new(MockHost::new(warnings, gates));
    let session = SharedEnrollment::enroll(&machine, &test_binding(), &mut verify, Some(src))
        .await
        .unwrap();
    (machine, session)
}

pub(crate) fn op_call(name: &str, id: Uuid) -> Value {
    json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
        "name": name,
        "arguments": {"project_id": "project", "operation_id": id},
    }})
}
