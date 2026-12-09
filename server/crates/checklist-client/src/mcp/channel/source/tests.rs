mod round_two;

use super::*;
use crate::commands::Digest;
use crate::commands::mcp::{
    channel::{
        BrokerIo, Disposition, RequestWindow, StagedFile, decode_frame, dispatch_acknowledgment,
        read_frame, write_frame,
    },
    tests::upload_retry::{
        PROOF, Reply, Request, in_flight, scripted_server, scripted_server_with,
    },
};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{fs::File, sync::atomic::Ordering, time::Duration};
use tokio::io::{BufReader, duplex, split};

struct Host(bool);

impl SourceCapture for Host {
    fn git_capture_available(&self) -> bool {
        self.0
    }

    fn sign(&self, _: &str, _: Uuid, _: &str, report: Value) -> io::Result<Value> {
        Ok(report)
    }
}

fn binding(provider: &str, scope: &str) -> BrokerBinding {
    serde_json::from_value(json!({
        "provider": provider, "native_installation": "fixture-machine", "conversation": "fixture-conversation",
        "workspace_id": "fixture-workspace", "root_ref": "fixture-root", "root_fingerprint": "ab".repeat(32),
        "binding_scope": scope, "roles": ["worker"], "capabilities": ["work_submit", "attachment_add", "task_get"],
    })).unwrap()
}

#[test]
fn native_and_container_workers_need_a_matching_scope_and_available_git() {
    for (provider, scope) in [
        ("codex", "codex_cli"),
        ("claude", "claude_cli"),
        ("claude", "claude_container"),
        ("codex", "codex_container"),
    ] {
        let binding = binding(provider, scope);
        assert!(source_enabled(&binding, &Host(true)));
        assert!(!source_enabled(&binding, &Host(false)));
    }
    assert!(!source_enabled(
        &binding("claude", "codex_container"),
        &Host(true)
    ));
    assert!(!source_enabled(
        &binding("claude", "claude_desktop"),
        &Host(true)
    ));
}

#[test]
fn child_sessions_and_workers_without_both_grants_cannot_capture() {
    let root = binding("codex", "codex_container");
    let mut binding = root.clone();
    binding.subagent = Some("fixture-child".into());
    assert!(!source_enabled(&binding, &Host(true)));
    let mut binding = root.clone();
    binding.parent_session = Some("fixture-parent".into());
    assert!(!source_enabled(&binding, &Host(true)));
    for missing in ["work_submit", "attachment_add", "task_get"] {
        let mut binding = root.clone();
        binding.capabilities.remove(missing);
        assert!(!source_enabled(&binding, &Host(true)));
    }
}

#[test]
fn malformed_attempt_is_refused_before_dispatch() {
    let mut request = capture_request(None);
    request["params"]["arguments"]["attempt_id"] = json!("none");
    let reply = parse_selection(&request, &json!(1))
        .err()
        .expect("invalid attempt accepted");
    assert_eq!(structured(&reply)["error"]["code"], "INVALID_INPUT");
}

#[tokio::test]
async fn noncurrent_attempt_is_refused_before_capture() {
    let (session, requests) = scripted_server(vec![capture_ticket(Uuid::new_v4())]).await;
    let mut mcp = Mcp::new(session);
    let (reply, announced) = exchange(&mut mcp, None, Duration::from_secs(2)).await;
    assert_eq!(structured(&reply)["error"]["code"], "STALE_CLAIM");
    assert!(announced.is_none());
    let requests = requests.await.unwrap();
    assert_eq!(requests[0].path, "/v1/projects/project/tickets/task");
}

#[tokio::test]
async fn source_replay_reuses_the_upload_and_registers_only_after_publication() {
    let fixture = CaptureFixture::new();
    let (mut mcp, requests) = fixture
        .after_put(vec![
            Reply::Json("409 Conflict", in_flight(fixture.commit)),
            fixture.published(),
            fixture.registered(),
        ])
        .await;
    let replay = mcp.source_stages.keys().copied().next().unwrap();
    let (refused, _) = exchange(&mut mcp, Some(replay), Duration::from_secs(1)).await;
    let data = structured(&refused);
    assert_eq!(data["command_id"], json!(replay));
    assert_eq!(data["command_outcome"], "unknown");
    assert_eq!(data["error"]["code"], "OBJECT_TRANSFER_IN_FLIGHT");
    assert!(mcp.source_stages.contains_key(&replay));

    let (reply, _) = exchange(&mut mcp, Some(replay), Duration::from_secs(5)).await;
    fixture.assert_registered(&reply);
    assert!(mcp.source_stages.is_empty());
    let requests = requests.await.unwrap();
    for commit in &requests[2..4] {
        fixture.assert_commit(commit);
    }
    fixture.assert_registration(&requests[4]);
}

async fn assert_replay_after_broker_timeout(wait_for_operation: bool) {
    let fixture = CaptureFixture::new();
    let mut replies = Vec::new();
    let operation = Uuid::new_v4();
    if wait_for_operation {
        replies.push(Reply::Json(
            "202 Accepted",
            json!({
                "command_id":fixture.commit,"command_outcome":"accepted","operation_id":operation,
            }),
        ));
    }
    replies.extend([Reply::Hold, fixture.published(), fixture.registered()]);
    let (mut mcp, requests) = fixture.after_put(replies).await;
    let (timed_out, announced) = exchange(
        &mut mcp,
        Some(fixture.registration),
        Duration::from_millis(600),
    )
    .await;
    assert_eq!(announced, Some(fixture.registration));
    let returned = returned_id(&timed_out);
    assert_eq!(Some(returned), announced);

    let (reply, _) = exchange(&mut mcp, Some(returned), Duration::from_secs(5)).await;
    fixture.assert_registered(&reply);
    assert!(mcp.source_stages.is_empty());
    let requests = requests.await.unwrap();
    fixture.assert_commit(&requests[2]);
    let other = if wait_for_operation {
        let path = format!("/v1/operations/{operation}/wait?");
        assert!(requests[3].path.starts_with(&path));
        4
    } else {
        3
    };
    fixture.assert_commit(&requests[other]);
    fixture.assert_registration(&requests[other + 1]);
}

#[tokio::test]
async fn source_replays_the_returned_id_after_the_broker_times_out() {
    assert_replay_after_broker_timeout(false).await;
    assert_replay_after_broker_timeout(true).await;
}

#[tokio::test]
async fn source_replays_registration_after_the_request_is_lost() {
    let fixture = CaptureFixture::new();
    let (mut mcp, requests) = fixture
        .after_put(vec![fixture.published(), Reply::Drop, fixture.registered()])
        .await;
    let replay = mcp.source_stages.keys().copied().next().unwrap();
    let (lost, announced) = exchange(&mut mcp, Some(replay), Duration::from_secs(5)).await;
    let returned = returned_id(&lost);
    assert_eq!(Some(returned), announced);
    let (reply, _) = exchange(&mut mcp, Some(returned), Duration::from_secs(5)).await;
    fixture.assert_registered(&reply);
    assert!(mcp.source_stages.is_empty());
    let requests = requests.await.unwrap();
    fixture.assert_commit(&requests[2]);
    for registration in &requests[3..] {
        fixture.assert_registration(registration);
    }
    assert_eq!(requests[3].body, requests[4].body);
}

#[tokio::test]
async fn source_resumes_when_put_stores_the_archive_but_loses_the_reply() {
    let fixture = CaptureFixture::new();
    let (release, hold) = tokio::sync::oneshot::channel();
    let (session, requests) = scripted_server_with(|origin| {
        fixture
            .start(origin, Reply::CapturePut(hold, false))
            .into_iter()
            .chain([
                capture_ticket(ATTEMPT), // accepted
                capture_ticket(ATTEMPT), // unknown outcome
                Reply::Json(
                    "503 Service Unavailable",
                    json!({"error":{"code":"OBJECT_STORE_UNAVAILABLE"}}),
                ),
                fixture.published(),
                fixture.registered(),
            ])
            .collect()
    })
    .await;
    let mut mcp = Mcp::new(session);
    let (accepted, announced) = exchange(&mut mcp, None, Duration::from_millis(600)).await;
    let command = accepted_id(&accepted);
    assert_eq!(announced, Some(command));
    assert_eq!(command, fixture.registration);
    release.send(()).unwrap();
    let outcome = operation(&mut mcp, "operation_wait", command, "project").await;
    assert_eq!(returned_id(&outcome), command);

    let (unavailable, _) = exchange(&mut mcp, Some(command), Duration::from_secs(5)).await;
    assert_eq!(returned_id(&unavailable), command);
    assert!(mcp.source_stages.contains_key(&command));
    let (reply, _) = exchange(&mut mcp, Some(command), Duration::from_secs(5)).await;
    fixture.assert_registered(&reply);
    assert!(mcp.source_stages.is_empty());
    let requests = requests.await.unwrap();
    fixture.assert_put(&requests[5]);
    fixture.assert_commit(&requests[8]);
    fixture.assert_commit(&requests[9]);
    fixture.assert_registration(&requests[10]);
}

#[tokio::test]
async fn source_completes_after_the_call_returns_an_operation() {
    let fixture = CaptureFixture::new();
    let (release, hold) = tokio::sync::oneshot::channel();
    let (session, requests) = scripted_server_with(|origin| {
        fixture
            .start(origin, Reply::CapturePut(hold, true))
            .into_iter()
            .chain([
                capture_ticket(ATTEMPT), // accepted
                capture_ticket(ATTEMPT), // running
                fixture.published(),
                fixture.registered(),
                fixture.registered(),
                fixture.registered(),
            ])
            .collect()
    })
    .await;
    let mut mcp = Mcp::new(session);
    let (reply, _) = exchange(&mut mcp, None, Duration::from_millis(600)).await;
    let command = accepted_id(&reply);
    let wrong = operation(&mut mcp, "operation_get", command, "other-project").await;
    assert_eq!(structured(&wrong)["error"]["code"], "OPERATION_NOT_FOUND");
    let running = operation(&mut mcp, "operation_get", command, "project").await;
    assert_eq!(accepted_id(&running), command);
    release.send(()).unwrap();
    let finished = operation(&mut mcp, "operation_wait", command, "project").await;
    fixture.assert_registered(&finished);
    assert_eq!(structured(&finished)["wait"]["finished"], true);
    let (replayed, _) = exchange(&mut mcp, Some(command), Duration::from_secs(2)).await;
    fixture.assert_registered(&replayed);
    let requests = requests.await.unwrap();
    assert_eq!(requests.len(), 12);
    fixture.assert_put(&requests[5]);
    fixture.assert_commit(&requests[8]);
    fixture.assert_registration(&requests[9]);
}

#[tokio::test]
async fn source_expired_proof_requires_a_fresh_capture_after_a_terminal_refusal() {
    let original_expiry = "2026-12-09T17:00:30Z";
    let replay_time = "2026-12-09T17:00:31Z";
    let expired = CaptureFixture::new();
    let fresh = CaptureFixture::new();
    let (session, requests) = scripted_server_with(|origin| {
        [
            expired.registration_admission(),
            admission(expired.commit, PROOF),
            expired.published(),
            Reply::Drop,
            expired.registration_at(replay_time),
        ]
        .into_iter()
        .chain(fresh.start(origin, put_ok()))
        .chain([
            fresh.published(),
            fresh.registration_at(replay_time),
            fresh.registered(),
        ])
        .collect()
    })
    .await;
    let mut mcp = Mcp::new(session);
    let pending = seed_pending(&mcp, &expired).await;
    mcp.source_stages.insert(expired.registration, pending);
    let replay = Some(expired.registration);
    let (lost, _) = exchange_as(
        &mut mcp,
        replay,
        Duration::from_secs(5),
        SigningHost(original_expiry),
    )
    .await;
    assert_eq!(Some(returned_id(&lost)), replay);
    let (refused, _) = exchange(&mut mcp, replay, Duration::from_secs(5)).await;
    assert_eq!(structured(&refused)["error"]["code"], RESTART_REQUIRED);
    assert!(mcp.source_stages.is_empty());

    let (reply, _) = exchange(&mut mcp, None, Duration::from_secs(5)).await;
    fresh.assert_registered(&reply);
    let requests = requests.await.unwrap();
    expired.assert_registration(&requests[3]);
    expired.assert_registration(&requests[4]);
    assert_eq!(requests[3].body["expires_at"], original_expiry);
    assert_eq!(requests[3].digest, requests[4].digest);
    fresh.assert_put(&requests[10]);
    fresh.assert_commit(&requests[11]);
    fresh.assert_registration(&requests[12]);
}

#[tokio::test]
async fn source_capture_capacity_recovers_after_pending_entries_expire() {
    let entries: Vec<_> = (0..super::super::super::MAX_PENDING)
        .map(|_| CaptureFixture::new())
        .collect();
    let fresh = CaptureFixture::new();
    let (session, requests) = scripted_server_with(|origin| {
        entries
            .iter()
            .flat_map(CaptureFixture::pending_admissions)
            .chain([capture_ticket(ATTEMPT)])
            .chain(fresh.start(origin, put_ok()))
            .chain([fresh.published(), fresh.registered(), fresh.registered()])
            .collect()
    })
    .await;
    let mut mcp = Mcp::new(session);
    for entry in &entries {
        let pending = seed_pending(&mcp, entry).await;
        mcp.source_stages.insert(entry.registration, pending);
    }
    let (full, _) = exchange(&mut mcp, None, Duration::from_secs(5)).await;
    assert_eq!(
        structured(&full)["error"]["code"],
        "SOURCE_CAPTURE_REPLAY_REQUIRED"
    );
    assert_eq!(mcp.source_stages.len(), entries.len());
    for pending in mcp.source_stages.values_mut() {
        pending.expires_at = Instant::now();
    }
    let expired = entries[0].registration;
    let (outcome, _) = exchange(&mut mcp, Some(expired), Duration::from_secs(5)).await;
    assert_eq!(returned_id(&outcome), expired);
    assert!(mcp.source_stages.is_empty());

    let (reply, _) = exchange(&mut mcp, None, Duration::from_secs(5)).await;
    fresh.assert_registered(&reply);
    assert_eq!(requests.await.unwrap().len(), entries.len() * 2 + 10);
}

fn put_ok() -> Reply {
    Reply::Json("200 OK", json!({}))
}

async fn seed_pending(mcp: &Mcp, fixture: &CaptureFixture) -> PendingCapture {
    let mut live = async |_| Ok(None);
    let mut check = super::super::LiveBinding::new(None, &mut live);
    fixture.pending(&mcp.session, &mut check).await
}

async fn exchange(mcp: &mut Mcp, replay: Option<Uuid>, budget: Duration) -> (Value, Option<Uuid>) {
    exchange_as(mcp, replay, budget, SigningHost("2026-12-09T17:01:00Z")).await
}

async fn exchange_as(
    mcp: &mut Mcp,
    replay: Option<Uuid>,
    budget: Duration,
    host: SigningHost,
) -> (Value, Option<Uuid>) {
    exchange_request(mcp, capture_request(replay), replay, budget, host).await
}

async fn exchange_request(
    mcp: &mut Mcp,
    request: Value,
    replay: Option<Uuid>,
    budget: Duration,
    host: impl SourceCapture,
) -> (Value, Option<Uuid>) {
    let window = RequestWindow {
        id: request["id"].clone(),
        replay,
        deadline: Instant::now() + budget,
    };
    let (broker, shim) = duplex(4096);
    let mut shim = BufReader::new(shim);
    let broker = async {
        let (reader, mut writer) = split(broker);
        let mut reader = BufReader::new(reader);
        let mut io = BrokerIo::new(&mut reader, &mut writer);
        let source: Arc<dyn SourceCapture> = Arc::new(host);
        let mut live = async |_| Ok(None);
        let binding = binding("codex", "codex_container");
        io.exchange(mcp, &binding, (Some(&source), &mut live), request, window)
            .await
    };
    let (reply, announced) = tokio::join!(broker, acknowledge(&mut shim));
    let (reply, disposition) = reply.unwrap().unwrap();
    assert!(disposition == Disposition::Continue);
    (reply, announced)
}

async fn operation(mcp: &mut Mcp, name: &str, command: Uuid, project: &str) -> Value {
    let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
        "name":name,"arguments":{"project_id":project,"operation_id":command}
    }});
    exchange_request(
        mcp,
        request,
        None,
        Duration::from_secs(2),
        SigningHost("2026-12-09T17:01:00Z"),
    )
    .await
    .0
}

fn accepted_id(reply: &Value) -> Uuid {
    let data = structured(reply);
    assert_eq!(data["command_outcome"], "accepted");
    assert_eq!(data["operation_id"], data["command_id"]);
    serde_json::from_value(data["operation_id"].clone()).unwrap()
}

async fn acknowledge(shim: &mut BufReader<tokio::io::DuplexStream>) -> Option<Uuid> {
    let frame = read_frame(shim, crate::commands::FRAME_BYTES)
        .await
        .unwrap()?;
    let notice = decode_frame(&frame).unwrap();
    let command = serde_json::from_value(notice["dispatch_command_id"].clone()).unwrap();
    let ack = dispatch_acknowledgment(&notice["id"], Some(command));
    write_frame(shim, &ack).await.unwrap();
    Some(command)
}

fn returned_id(reply: &Value) -> Uuid {
    let data = structured(reply);
    assert_eq!(data["error"]["code"], "COMMAND_OUTCOME_UNKNOWN");
    serde_json::from_value(data["command_id"].clone()).unwrap()
}

fn structured(reply: &Value) -> &Value {
    &reply["result"]["structuredContent"]
}

struct SigningHost(&'static str);

impl SourceCapture for SigningHost {
    fn stage(&self, _: &[String], _: Instant) -> io::Result<(StagedFile, Value)> {
        let file = File::open(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/mcp/channel/source_upload/archive.fixture"
        ))?;
        Ok((
            file.into(),
            json!({"bytes": ARCHIVE.len(), "archive_sha256": Digest::hash(ARCHIVE)}),
        ))
    }

    fn sign(&self, _: &str, _: Uuid, _: &str, report: Value) -> io::Result<Value> {
        static SIGN_COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let signature = SIGN_COUNT.fetch_add(1, Ordering::Relaxed);
        Ok(json!({"report":report, "signature":signature, "expires_at": self.0}))
    }
}

struct CaptureFixture {
    registration: Uuid,
    reservation: Uuid,
    commit: Uuid,
    upload: Uuid,
    object: Value,
}

const REGISTRATION_PROOF: &str = "fixture-registration-admission";
const ATTEMPT: Uuid = uuid::uuid!("42d2043a-895a-4976-8d60-b0811409e105");
const ARCHIVE: &[u8] = include_bytes!("../source_upload/archive.fixture");

impl CaptureFixture {
    fn new() -> Self {
        Self {
            registration: Uuid::new_v4(),
            reservation: Uuid::new_v4(),
            commit: Uuid::new_v4(),
            upload: Uuid::new_v4(),
            object: json!({
                "state":"published","object_id":Uuid::new_v4(),"object_version":1,
                "size":ARCHIVE.len(),"sha256":Digest::hash(ARCHIVE),
            }),
        }
    }

    async fn after_put(&self, replies: Vec<Reply>) -> (Mcp, tokio::task::JoinHandle<Vec<Request>>) {
        let (session, requests) = scripted_server(
            self.pending_admissions()
                .into_iter()
                .chain(replies)
                .collect(),
        )
        .await;
        let mut mcp = Mcp::new(session);
        let pending = seed_pending(&mcp, self).await;
        mcp.source_stages.insert(self.registration, pending);
        (mcp, requests)
    }

    async fn pending(
        &self,
        session: &Session,
        check: &mut super::super::LiveBinding<
            '_,
            impl AsyncFnMut(bool) -> io::Result<Option<Value>>,
        >,
    ) -> PendingCapture {
        let (selection, _) = parse_selection(&capture_request(None), &json!(1)).unwrap();
        let registration = session.admit().await.unwrap();
        let commit = super::super::source_upload::UploadCommit::prepare(
            session,
            &self.upload.to_string(),
            check,
        )
        .await
        .unwrap();
        PendingCapture {
            selection,
            registration,
            upload: UploadedSource {
                commit,
                details: json!({"bytes":1}),
                expected: serde_json::from_value(self.object.clone()).unwrap(),
            },
            signed: None,
            expires_at: Instant::now() + REPLAY_WINDOW,
        }
    }

    fn registration_admission(&self) -> Reply {
        admission(self.registration, REGISTRATION_PROOF)
    }

    fn pending_admissions(&self) -> [Reply; 2] {
        [self.registration_admission(), admission(self.commit, PROOF)]
    }

    fn start(&self, origin: &str, put: Reply) -> [Reply; 6] {
        let mut reserved = self.object.clone();
        reserved["state"] = json!("reserved");
        reserved["upload_id"] = json!(self.upload);
        reserved["transfer"] = self.transfer(origin);
        [
            capture_ticket(ATTEMPT),
            self.registration_admission(),
            admission(self.reservation, PROOF),
            Reply::Json(
                "200 OK",
                json!({"command_id":self.reservation,"command_outcome":"succeeded","data":reserved}),
            ),
            admission(self.commit, PROOF),
            put,
        ]
    }

    fn transfer(&self, origin: &str) -> Value {
        json!({
            "url": format!("{origin}/archive?fixture=1"),
            "headers": {
                "x-checklist-grant": Uuid::new_v4(),
                "content-length": ARCHIVE.len().to_string(),
                "x-amz-checksum-sha256": STANDARD.encode(Digest::hash(ARCHIVE).as_bytes()),
            }
        })
    }

    fn published(&self) -> Reply {
        Reply::Json(
            "200 OK",
            json!({
                "command_id":self.commit,"command_outcome":"succeeded","data":self.object,
            }),
        )
    }

    fn registered(&self) -> Reply {
        Reply::Json(
            "200 OK",
            json!({"command_id":self.registration,"command_outcome":"succeeded"}),
        )
    }

    fn registration_at(&self, now: &'static str) -> Reply {
        let command = self.registration;
        Reply::Check(Box::new(move |request| {
            check_proof_expiry(request, command, now)
        }))
    }

    fn assert_registered(&self, reply: &Value) {
        assert_eq!(structured(reply)["command_id"], json!(self.registration));
        assert_eq!(structured(reply)["command_outcome"], "succeeded");
    }

    fn assert_commit(&self, request: &Request) {
        assert_eq!(
            request.path,
            format!("/v1/projects/project/uploads/{}/commit", self.upload)
        );
        assert_admission(request, self.commit, PROOF);
    }

    fn assert_put(&self, request: &Request) {
        assert_eq!(request.path, "/archive?fixture=1");
        assert_eq!(request.digest, Digest::hash(ARCHIVE));
    }

    fn assert_registration(&self, request: &Request) {
        assert_eq!(request.path, "/v1/commands/source_capture_register");
        assert_eq!(
            request.body["report"]["object_id"],
            self.object["object_id"]
        );
        assert_admission(request, self.registration, REGISTRATION_PROOF);
    }
}

fn check_proof_expiry(request: &Request, command: Uuid, now: &str) -> (&'static str, Value) {
    let expiry = request.body["expires_at"].as_str().unwrap();
    if expiry <= now {
        return (
            "409 Conflict",
            json!({"command_id":command,"command_outcome":"rejected",
            "error":{"code":"SOURCE_ATTESTATION_REFUSED"}}),
        );
    }
    (
        "200 OK",
        json!({"command_id":command,"command_outcome":"succeeded"}),
    )
}

fn assert_admission(request: &Request, command: Uuid, proof: &str) {
    assert!(
        request
            .headers
            .contains(&format!("checklist-command-id: {command}\r\n"))
    );
    assert!(
        request
            .headers
            .contains(&format!("checklist-command-admission: {proof}\r\n"))
    );
}

fn admission(command: Uuid, proof: &str) -> Reply {
    Reply::Json(
        "200 OK",
        json!({"command_id":command,"command_admission":proof}),
    )
}

fn capture_request(command: Option<Uuid>) -> Value {
    let mut request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":SOURCE_TOOL,
        "arguments":{"project_id":"project","task_id":"task","attempt_id":ATTEMPT,
                     "ticket_revision":1,"attempt_revision":1}
    }});
    if let Some(command) = command {
        request["params"]["_meta"][super::super::super::COMMAND_ID] = json!(command);
    }
    request
}

fn capture_ticket(attempt: Uuid) -> Reply {
    Reply::Json(
        "200 OK",
        json!({"data":{
            "id":"task","project_id":"project","active_attempt_id":attempt,"revision":1,
        }}),
    )
}
