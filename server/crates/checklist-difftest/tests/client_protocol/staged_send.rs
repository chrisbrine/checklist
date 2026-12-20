use super::*;
use checklist_client::commands::mcp::channel::{
    ChannelOptions, SourceCapture, StagedFile, dispatch_acknowledgment, read_frame, read_value,
    serve_with_workspace_and_source, stamp_deadline, write_frame,
};
use std::{fs::File, io, sync::atomic::AtomicBool};

const INPUT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/W3c/icon-finder.png");
const BYTES: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/fixtures/W3c/icon-finder.png"
));

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Asset {
    Git,
    Attachment,
    Icon,
}

impl Asset {
    fn tool(self) -> &'static str {
        match self {
            Self::Git => "work_source_capture",
            Self::Attachment => "attachment_add",
            Self::Icon => "project_icon_import",
        }
    }

    fn arguments(self, attempt: Uuid) -> Value {
        match self {
            Self::Git => json!({"project_id":"project","task_id":"ticket","attempt_id":attempt,
                "ticket_revision":1,"attempt_revision":1}),
            Self::Attachment => json!({"project_id":"project","task_id":"ticket","path":"fixture"}),
            Self::Icon => json!({"project_id":"project","path":"fixture"}),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Boundary {
    Reserve,
    Transfer,
    Commit,
    Register,
    RegisterAfterSign,
    Replay,
}

#[tokio::test]
async fn staged_reservations_recheck_after_command_admission() {
    for asset in [Asset::Git, Asset::Attachment, Asset::Icon] {
        check_boundary(asset, Boundary::Reserve, &[]).await;
    }
}

#[tokio::test]
async fn staged_transfers_recheck_after_reservation() {
    for asset in [Asset::Git, Asset::Attachment, Asset::Icon] {
        check_boundary(asset, Boundary::Transfer, &["reserve"]).await;
    }
}

#[tokio::test]
async fn git_and_icon_commits_recheck_after_transfer() {
    for asset in [Asset::Git, Asset::Icon] {
        check_boundary(asset, Boundary::Commit, &["reserve", "put"]).await;
    }
}

#[tokio::test]
async fn git_registration_rechecks_after_commit() {
    check_boundary(
        Asset::Git,
        Boundary::Register,
        &["reserve", "put", "commit"],
    )
    .await;
}

#[tokio::test]
async fn git_registration_rechecks_after_signing() {
    check_boundary(
        Asset::Git,
        Boundary::RegisterAfterSign,
        &["reserve", "put", "commit", "sign"],
    )
    .await;
}

#[tokio::test]
async fn attachment_publication_and_icon_registration_recheck_after_ack() {
    check_boundary(Asset::Attachment, Boundary::Register, &["reserve", "put"]).await;
    check_boundary(
        Asset::Icon,
        Boundary::Register,
        &["reserve", "put", "commit"],
    )
    .await;
}

#[tokio::test]
async fn staged_attachment_and_icon_replays_recheck_after_ack() {
    check_boundary(
        Asset::Attachment,
        Boundary::Replay,
        &["reserve", "put", "mcp", "mcp"],
    )
    .await;
    check_boundary(
        Asset::Icon,
        Boundary::Replay,
        &["reserve", "put", "commit", "mcp", "mcp"],
    )
    .await;
}

struct StageRun {
    asset: Asset,
    boundary: Boundary,
    lost: AtomicBool,
    admissions: AtomicUsize,
    calls: Mutex<Vec<&'static str>>,
    attempt: Uuid,
    upload: Uuid,
    object: Uuid,
}

impl StageRun {
    fn current(&self) -> io::Result<Option<Value>> {
        if self.lost.load(Ordering::SeqCst) {
            return Err(io::Error::other("fixture binding ended"));
        }
        Ok(None)
    }

    fn lose_if(&self, boundary: Boundary) {
        if self.boundary == boundary {
            self.lost.store(true, Ordering::SeqCst);
        }
    }

    fn record(&self, call: &'static str) {
        self.calls.lock().unwrap().push(call);
    }

    fn receipt(&self, state: &str) -> Value {
        json!({"state":state,"upload_id":self.upload,"object_id":self.object,
            "object_version":1,"size":BYTES.len(),"sha256":Digest::hash(BYTES)})
    }
}

impl SourceCapture for StageRun {
    fn verify_capture(&self) -> io::Result<()> {
        self.current().map(|_| ())
    }

    fn stage(&self, _: &[String], _: tokio::time::Instant) -> io::Result<(StagedFile, Value)> {
        let details = json!({"bytes":BYTES.len(),"archive_sha256":Digest::hash(BYTES)});
        Ok((File::open(INPUT)?.into(), details))
    }

    fn stage_file(
        &self,
        path: &str,
        _: u64,
        _: tokio::time::Instant,
    ) -> io::Result<(StagedFile, u64, String)> {
        assert_eq!(path, "fixture");
        Ok((
            File::open(INPUT)?.into(),
            BYTES.len() as u64,
            Digest::hash(BYTES).to_string(),
        ))
    }

    fn sign(&self, _: &str, _: Uuid, _: &str, _: Value) -> io::Result<Value> {
        self.record("sign");
        self.lose_if(Boundary::RegisterAfterSign);
        Ok(json!({}))
    }
}

async fn check_boundary(asset: Asset, boundary: Boundary, expected: &[&str]) {
    let run = Arc::new(StageRun {
        asset,
        boundary,
        lost: AtomicBool::new(false),
        admissions: AtomicUsize::new(0),
        calls: Mutex::default(),
        attempt: Uuid::new_v4(),
        upload: Uuid::new_v4(),
        object: Uuid::new_v4(),
    });
    let installation = installation();
    let tls = Tls::spawn(|origin| routes(origin, installation, run.clone())).await;
    let mut machine = super::identity_send::resume(&tls, installation);
    let (broker, shim) = UnixStream::pair().unwrap();
    let host = serve_channel(&mut machine, broker, &run);
    let shim = use_channel(shim, &run);
    let (result, ()) = timeout(Duration::from_secs(10), async { tokio::join!(host, shim) })
        .await
        .expect("staged send fixture timed out");
    result.unwrap();
    assert_eq!(
        run.calls.lock().unwrap().as_slice(),
        expected,
        "{asset:?} {boundary:?}"
    );
}

async fn serve_channel(
    machine: &mut Machine,
    broker: UnixStream,
    run: &Arc<StageRun>,
) -> io::Result<()> {
    let mut binding = binding();
    binding.binding_scope = "codex_cli".into();
    binding.capabilities = [
        "attachment_add",
        "project_icon_import",
        "task_get",
        "work_submit",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    let (reader, mut writer) = broker.into_split();
    serve_with_workspace_and_source(
        machine,
        &binding,
        &mut BufReader::new(reader),
        &mut writer,
        |_| std::future::ready(run.current()),
        ChannelOptions {
            verified_workspace: Some("/fixture/workspace"),
            source: Some(run.clone()),
        },
    )
    .await
}

async fn use_channel(shim: UnixStream, run: &StageRun) {
    let mut shim = BufReader::new(shim);
    assert_eq!(read_value(&mut shim).await.unwrap(), json!({"ready":true}));
    let needs_ack =
        run.asset == Asset::Git || matches!(run.boundary, Boundary::Register | Boundary::Replay);
    let arguments = run.asset.arguments(run.attempt);
    send(&mut shim, run, 1, &arguments).await;
    let mut command = None;
    if needs_ack {
        command = Some(
            acknowledge(
                &mut shim,
                1,
                run.asset != Asset::Git && run.boundary == Boundary::Register,
                run,
            )
            .await,
        );
    }
    let mut reply = read_value(&mut shim).await.unwrap();
    if run.boundary == Boundary::Replay {
        let command = command.unwrap();
        assert_unknown(&reply, command);
        reply = replay_lost_binding(&mut shim, run, arguments, command).await;
    }
    assert_eq!(reply["result"]["isError"], true, "{reply}");
    assert!(read_frame(&mut shim, 4096).await.unwrap().is_none());
}

async fn replay_lost_binding(
    shim: &mut BufReader<UnixStream>,
    run: &StageRun,
    mut arguments: Value,
    command: Uuid,
) -> Value {
    arguments["command_id"] = json!(command);
    send(shim, run, 2, &arguments).await;
    assert_eq!(acknowledge(shim, 2, true, run).await, command);
    let reply = read_value(shim).await.unwrap();
    assert_unknown(&reply, command);
    reply
}

async fn send(shim: &mut BufReader<UnixStream>, run: &StageRun, id: u32, arguments: &Value) {
    let mut request = json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{
        "name":run.asset.tool(),"arguments":arguments
    }});
    stamp_deadline(
        &mut request,
        tokio::time::Instant::now() + Duration::from_secs(8),
    )
    .unwrap();
    write_frame(shim, &request).await.unwrap();
}

async fn acknowledge(
    shim: &mut BufReader<UnixStream>,
    id: u32,
    lose: bool,
    run: &StageRun,
) -> Uuid {
    let notice = read_value(shim).await.unwrap();
    assert_eq!(notice["id"], id);
    let command = serde_json::from_value(notice["dispatch_command_id"].clone()).unwrap();
    if lose {
        run.lost.store(true, Ordering::SeqCst);
    }
    write_frame(shim, &dispatch_acknowledgment(&json!(id), Some(command)))
        .await
        .unwrap();
    command
}

fn assert_unknown(reply: &Value, command: Uuid) {
    let result = &reply["result"]["structuredContent"];
    assert_eq!(result["command_id"], json!(command));
    assert_eq!(result["error"]["code"], "COMMAND_OUTCOME_UNKNOWN");
}

fn routes(origin: &str, installation: Installation, run: Arc<StageRun>) -> Router {
    let enrollment = challenge(installation, origin, "agent_enroll", AGENT_PATH);
    Router::new()
        .route(
            "/v1/auth/agents/challenge",
            post(move || async move { Json(json!({"data":enrollment})) }),
        )
        .route(
            AGENT_PATH,
            post(|| async { Json(credentials("verified-session", "agent")) }),
        )
        .route("/v1/projects/project/uploads", post(reserve))
        .with_state((run.clone(), origin.to_owned()))
        .route("/v1/command-admissions", post(admit))
        .route(
            "/v1/projects/project/tickets/ticket",
            axum::routing::get(ticket),
        )
        .route("/fixture-put", axum::routing::put(transfer))
        .route("/v1/projects/project/uploads/{id}/commit", post(commit))
        .route("/v1/commands/source_capture_register", post(register))
        .route("/mcp", post(mcp))
        .with_state(run)
}

async fn admit(State(run): State<Arc<StageRun>>) -> Json<Value> {
    let index = run.admissions.fetch_add(1, Ordering::SeqCst);
    if index == usize::from(run.asset == Asset::Git) {
        run.lose_if(Boundary::Reserve);
    }
    Json(json!({"command_id":Uuid::new_v4(),"command_admission":"fixture-proof"}))
}

async fn ticket(
    State(run): State<Arc<StageRun>>,
    axum::extract::OriginalUri(uri): axum::extract::OriginalUri,
) -> Json<Value> {
    assert_eq!(uri.query(), Some("source_attempt=true"));
    Json(json!({"data":{
        "id":"ticket","project_id":"project","active_attempt_id":run.attempt,"revision":1,
        "source_attempt":{
            "id":run.attempt,"project_id":"project","workspace_id":"workspace-1",
            "workspace_project_id":"project"
        }
    }}))
}

async fn reserve(
    State((run, origin)): State<(Arc<StageRun>, String)>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Json<Value> {
    run.record("reserve");
    assert_eq!(body["size"], BYTES.len());
    let digest = Digest::hash(BYTES);
    let checksum = format!(
        "{}=",
        encode_secret(digest.as_bytes())
            .replace('-', "+")
            .replace('_', "/")
    );
    let mut data = run.receipt("reserved");
    data["transfer"] = json!({"url":format!("{origin}/fixture-put?fixture=1"),"headers":{
        "content-length":BYTES.len().to_string(),"x-amz-checksum-sha256":checksum,
        "x-checklist-grant":Uuid::new_v4()
    }});
    run.lose_if(Boundary::Transfer);
    Json(command_reply(&headers, data))
}

async fn transfer(State(run): State<Arc<StageRun>>, body: axum::body::Bytes) -> StatusCode {
    run.record("put");
    assert_eq!(body.as_ref(), BYTES);
    run.lose_if(Boundary::Commit);
    StatusCode::NO_CONTENT
}

async fn commit(State(run): State<Arc<StageRun>>, headers: HeaderMap) -> Json<Value> {
    run.record("commit");
    if run.asset == Asset::Git {
        run.lose_if(Boundary::Register);
    }
    Json(command_reply(&headers, run.receipt("published")))
}

async fn register(State(run): State<Arc<StageRun>>, headers: HeaderMap) -> Json<Value> {
    run.record("register");
    Json(command_reply(&headers, json!({})))
}

fn command_reply(headers: &HeaderMap, data: Value) -> Value {
    json!({"command_id":headers["checklist-command-id"].to_str().unwrap(),
        "command_outcome":"succeeded","data":data})
}

async fn mcp(
    State(run): State<Arc<StageRun>>,
    Json(request): Json<Value>,
) -> axum::response::Response {
    if request["method"] == "tools/list" {
        return Json(
            json!({"jsonrpc":"2.0","id":request["id"],"result":{"tools":[{
                "name":run.asset.tool(),"inputSchema":{"type":"object"}
            }]}}),
        )
        .into_response();
    }
    run.record("mcp");
    StatusCode::SERVICE_UNAVAILABLE.into_response()
}
