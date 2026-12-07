use super::{CAPS, PRIVATE_HOOKS, append_tools, compare_swift_catalog, modern_catalog, rpc};
use crate::assembly::{Assembly, binding};
use crate::identity_fixture::{Key, pair, sign_command};
use checklist_client::commands::{
    Attestor, FRAME_BYTES, Installation, Machine,
    mcp::{Mcp, channel::serve_with_workspace},
};
use checklist_domain::identity::{
    Audience, BrokerBinding, Digest, EnrollmentPurpose, Envelope, KeyPurpose, MachineApproval,
};
use checklist_store_identity::Credentials;
use reqwest::{Method, RequestBuilder, StatusCode, header::CONTENT_TYPE};
use ring::{
    rand::SystemRandom,
    signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    os::{fd::AsRawFd, unix::net::UnixStream as StdUnixStream},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
    process::{ChildStdin, ChildStdout, Command},
    time::timeout,
};
use uuid::Uuid;

const DESCRIPTOR: i32 = 198;

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled native setup admission"
)]
async fn first_project_setup_admits_only_the_signed_native_workspace() {
    let server = Assembly::start().await;
    let other = Assembly::start().await;
    let (key, machine) = server.machine(CAPS).await;
    let mut binding = binding("worker", &Uuid::new_v4().to_string(), CAPS);
    binding.binding_scope = "codex_cli".into();
    binding.workspace_id = "fresh-native-workspace".into();
    binding.root_ref = "fresh-native-root".into();
    binding.root_fingerprint = Digest::hash(b"synthetic verified native workspace");
    let workspace = json!({"binding":binding,"workspace_path":"/fixture/native/project"});
    let post = |path: &str, body: &Value| {
        server
            .request(Method::POST, path)
            .bearer_auth(&machine.access_token)
            .header(CONTENT_TYPE, "application/json")
            .body(body.to_string())
    };
    let command_id = Uuid::new_v4();
    let arguments = json!({"name":"Native First Project","key_prefix":"NF",
        "root_path":"/fixture/native/project","command_id":command_id});
    let challenge = json!({"setup":workspace,"arguments":arguments});
    assert_native_setup_scope(&other, &machine, &post, &challenge).await;
    let signed = assert_native_setup_signature(&post, &key, command_id, &challenge).await;
    let result = provision_native_workspace(&post, &key, &challenge, &signed).await;
    assert_native_workspace_admission(&server, &binding, &post, &challenge, &signed, &result).await;
    let reconnected = server.enroll(&machine, &key, &binding).await;
    assert_eq!(
        result["data"]["credentials"]["issuer_id"],
        reconnected.issuer_id
    );
}

const SETUP_CHALLENGE: &str = "/v1/auth/agents/challenge";
const SETUP_ENROLL: &str = "/v1/auth/agents/enroll";

async fn assert_native_setup_scope(
    other: &Assembly,
    machine: &Credentials,
    post: &impl Fn(&str, &Value) -> RequestBuilder,
    challenge: &Value,
) {
    let wrong_store = super::send(
        other
            .request(Method::POST, SETUP_CHALLENGE)
            .bearer_auth(&machine.access_token)
            .header(CONTENT_TYPE, "application/json")
            .body(challenge.to_string()),
    )
    .await;
    assert_eq!(wrong_store.status(), StatusCode::UNAUTHORIZED);
    let mut wrong_folder = challenge.clone();
    wrong_folder["arguments"]["root_path"] = json!("/fixture/another/project");
    assert_eq!(
        super::send(post(SETUP_CHALLENGE, &wrong_folder))
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
}

async fn assert_native_setup_signature(
    post: &impl Fn(&str, &Value) -> RequestBuilder,
    key: &Key,
    command_id: Uuid,
    challenge: &Value,
) -> Value {
    let (_, accepted) =
        super::json_response(post(SETUP_CHALLENGE, challenge), StatusCode::OK).await;
    let envelope: Envelope = serde_json::from_value(accepted["data"].clone()).unwrap();
    assert_eq!(envelope.command_id, command_id);
    let signed = json!({"setup":challenge["setup"],"arguments":challenge["arguments"],
        "challenge_id":envelope.challenge_id,"signature":key.wire_signature(&envelope)});
    let mut tampered = signed.clone();
    tampered["arguments"]["name"] = json!("Different signed intent");
    assert_eq!(
        super::send(post(SETUP_ENROLL, &tampered)).await.status(),
        StatusCode::FORBIDDEN
    );
    let mut rebound = signed.clone();
    rebound["setup"]["workspace_path"] = json!("/fixture/another/project");
    rebound["arguments"]["root_path"] = rebound["setup"]["workspace_path"].clone();
    assert_eq!(
        super::send(post(SETUP_ENROLL, &rebound)).await.status(),
        StatusCode::FORBIDDEN
    );
    signed
}

async fn provision_native_workspace(
    post: &impl Fn(&str, &Value) -> RequestBuilder,
    key: &Key,
    challenge: &Value,
    signed: &Value,
) -> Value {
    let mut another = challenge.clone();
    another["arguments"]["command_id"] = json!(Uuid::new_v4());
    let (_, accepted) = super::json_response(post(SETUP_CHALLENGE, &another), StatusCode::OK).await;
    let envelope: Envelope = serde_json::from_value(accepted["data"].clone()).unwrap();
    let competing = json!({"setup":challenge["setup"],"arguments":another["arguments"],
        "challenge_id":envelope.challenge_id,"signature":key.wire_signature(&envelope)});
    let (left, right) = tokio::join!(
        super::send(post(SETUP_ENROLL, signed)),
        super::send(post(SETUP_ENROLL, &competing))
    );
    let (success, refused) = if left.status().is_success() {
        (left, right)
    } else {
        (right, left)
    };
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
    assert_eq!(success.status(), StatusCode::OK);
    serde_json::from_slice(&success.bytes().await.unwrap()).unwrap()
}

async fn assert_native_workspace_admission(
    server: &Assembly,
    binding: &BrokerBinding,
    post: &impl Fn(&str, &Value) -> RequestBuilder,
    challenge: &Value,
    signed: &Value,
    result: &Value,
) {
    let project = result["data"]["project"]["id"].as_str().unwrap();
    let credentials = &result["data"]["credentials"];
    assert_eq!(credentials["audience"], "agent");
    let projects = server
        .request(Method::GET, "/v1/projects")
        .bearer_auth(credentials["access_token"].as_str().unwrap());
    super::json_response(projects, StatusCode::OK).await;
    super::json_response(server.get("/v1/projects", &server.db.owner), StatusCode::OK).await;
    assert_eq!(
        super::send(post(SETUP_ENROLL, signed)).await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        super::send(post(SETUP_CHALLENGE, challenge)).await.status(),
        StatusCode::FORBIDDEN
    );
    let counts: (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM checklist.projects WHERE name='Native First Project'),
                (SELECT count(*) FROM checklist.workspace_grants WHERE project_id=$1 AND id=$2),
                (SELECT count(*) FROM checklist.session_projects WHERE project_id=$1 AND session_id=$3)",
    ).bind(project).bind(&binding.workspace_id).bind(credentials["issuer_id"].as_str().unwrap())
        .fetch_one(&server.db.pool).await.unwrap();
    assert_eq!(counts, (1, 1, 1));
}

unsafe extern "C" {
    fn dup2(old: i32, new: i32) -> i32;
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires the qualified Rust stdio shim and assembled MCP"
)]
async fn rust_stdio_compares_disconnected_and_enrolled_catalogs() {
    let server = Assembly::start().await;
    let (key, machine) = server.machine(CAPS).await;
    let worker = server
        .enroll(&machine, &key, &binding("worker", "stdio-worker", CAPS))
        .await;
    let expected = modern_catalog(&mut Mcp::new(server.session(&worker))).await;
    let path = std::env::var_os("CHECKLIST_5B_SHIM").expect("qualified fixture stdio shim");

    let workspace = "/fixture/native/project";
    let mut setup_binding = binding("worker", &Uuid::new_v4().to_string(), CAPS);
    setup_binding.roles.insert("reviewer".into());
    setup_binding.binding_scope = "codex_cli".into();
    setup_binding.workspace_id = "stdio-fresh-root".into();
    setup_binding.root_ref = "stdio-fresh-native-ref".into();
    setup_binding.root_fingerprint = Digest::hash(b"synthetic stdin workspace");
    let mut setup = Some((setup_machine(&server).await, setup_binding));
    let swift = super::swift_catalog();
    let mut differences = 0;
    for scope in ["disconnected", "worker", "setup"] {
        let (mut child, broker) =
            launch_stdio_shim(&server, &worker, &path, scope, &mut setup, workspace);
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let actual = initialize_stdio_catalog(&mut stdin, &mut stdout).await;
        if let Some(reference) = swift.as_ref().filter(|_| scope != "worker") {
            differences += compare_swift_catalog(scope, &actual, &reference[scope]["tools_list"]);
        }
        if scope == "worker" {
            assert_eq!(
                actual, expected,
                "Rust stdio and direct HTTPS tool catalogs differ"
            );
        } else if scope == "disconnected" {
            assert!(actual.contains_key("service_info"));
            assert_eq!(actual.len(), 1);
            assert_disconnected_stdio_call(&mut stdin, &mut stdout).await;
        } else {
            assert_stdio_workspace_setup(&mut stdin, &mut stdout, &actual).await;
        }
        drop(stdin);
        await_stdio_shutdown(child, broker).await;
    }
    assert_eq!(
        differences, 0,
        "unexplained disconnected or setup catalog differences"
    );
}

fn launch_stdio_shim(
    server: &Assembly,
    worker: &Credentials,
    path: &std::ffi::OsStr,
    scope: &str,
    setup: &mut Option<(Machine, BrokerBinding)>,
    workspace: &'static str,
) -> (tokio::process::Child, Option<tokio::task::JoinHandle<()>>) {
    let mut command = Command::new(path);
    command
        .args(["--server", &server.origin, "mcp"])
        .env_clear()
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut peer = None;
    let mut inherited = None;
    if scope != "disconnected" {
        let (parent, child) = StdUnixStream::pair().expect("fixture broker socket");
        let fd = child.as_raw_fd();
        assert_ne!(fd, DESCRIPTOR);
        install_broker_descriptor(&mut command, fd);
        peer = Some(parent);
        inherited = Some(child);
    }
    let child = command.spawn().expect("launch qualified Rust stdio shim");
    drop(inherited);
    let broker = peer.map(|peer| {
        peer.set_nonblocking(true).unwrap();
        let peer = UnixStream::from_std(peer).unwrap();
        if scope == "setup" {
            let (machine, binding) = setup.take().unwrap();
            tokio::spawn(setup_broker(peer, machine, binding, workspace))
        } else {
            tokio::spawn(broker(
                server.origin.clone(),
                peer,
                Mcp::new(server.session(worker)),
            ))
        }
    });
    (child, broker)
}

fn install_broker_descriptor(command: &mut Command, fd: i32) {
    command.env("CHECKLIST_BROKER_FD", DESCRIPTOR.to_string());
    // SAFETY: dup2 is async-signal-safe between fork and exec, and the
    // inherited endpoint is held open until spawn returns.
    unsafe {
        command.pre_exec(move || {
            if dup2(fd, DESCRIPTOR) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

async fn initialize_stdio_catalog(
    stdin: &mut ChildStdin,
    stdout: &mut BufReader<ChildStdout>,
) -> BTreeMap<String, Value> {
    let init = exchange(
        stdin,
        stdout,
        rpc(
            1,
            "initialize",
            json!({
                "protocolVersion":"2025-11-25","capabilities":{},
                "clientInfo":{"name":"checklist-3i","version":"1"},
            }),
        ),
    )
    .await;
    assert_eq!(init["result"]["protocolVersion"], "2025-11-25");
    let ready = json!({"jsonrpc":"2.0","method":"notifications/initialized"});
    stdin
        .write_all(format!("{ready}\n").as_bytes())
        .await
        .unwrap();
    let listed = exchange(stdin, stdout, rpc(2, "tools/list", json!({}))).await;
    let mut actual = BTreeMap::new();
    let cursor = append_tools(&mut actual, &listed);
    assert!(
        cursor.is_null(),
        "stdio catalog must fit the legacy single page"
    );
    assert!(PRIVATE_HOOKS.iter().all(|name| !actual.contains_key(*name)));
    actual
}

async fn assert_disconnected_stdio_call(
    stdin: &mut ChildStdin,
    stdout: &mut BufReader<ChildStdout>,
) {
    let info = stdio_call(stdin, stdout, 3, "service_info", json!({})).await;
    assert_eq!(info["result"]["isError"], false);
    for (id, name) in [(4, "message_send"), (5, "project_create")] {
        let denied = stdio_call(stdin, stdout, id, name, json!({})).await;
        assert_eq!(
            denied["result"]["structuredContent"]["error"]["code"],
            "BROKER_REQUIRED"
        );
    }
}

async fn stdio_call(
    stdin: &mut ChildStdin,
    stdout: &mut BufReader<ChildStdout>,
    id: u32,
    name: &str,
    arguments: Value,
) -> Value {
    exchange(
        stdin,
        stdout,
        rpc(id, "tools/call", json!({"name":name,"arguments":arguments})),
    )
    .await
}

async fn assert_stdio_workspace_setup(
    stdin: &mut ChildStdin,
    stdout: &mut BufReader<ChildStdout>,
    actual: &BTreeMap<String, Value>,
) {
    assert_eq!(
        actual.keys().map(String::as_str).collect::<Vec<_>>(),
        ["project_create", "service_info"]
    );
    let info = stdio_call(stdin, stdout, 3, "service_info", json!({})).await;
    assert_eq!(info["result"]["isError"], false);
    let denied = stdio_call(stdin, stdout, 4, "message_send", json!({})).await;
    assert_eq!(
        denied["result"]["structuredContent"]["error"]["code"],
        "PROJECT_SETUP_REQUIRED"
    );
    let command_id = Uuid::new_v4();
    let mut create = json!({"name":"Provisioned workspace","key_prefix":"PS",
        "command_id":command_id,"root_path":"/fixture/other"});
    let denied = stdio_call(stdin, stdout, 5, "project_create", create.clone()).await;
    assert_eq!(
        denied["result"]["structuredContent"]["error"]["code"],
        "WORKSPACE_MISMATCH"
    );
    create.as_object_mut().unwrap().remove("root_path");
    let created = stdio_call(stdin, stdout, 6, "project_create", create).await;
    assert_eq!(
        created["result"]["structuredContent"]["command_id"],
        json!(command_id)
    );
    assert_eq!(created["result"]["structuredContent"]["connected"], true);
    let listed = exchange(stdin, stdout, rpc(7, "tools/list", json!({}))).await;
    let mut enrolled = BTreeMap::new();
    append_tools(&mut enrolled, &listed);
    assert!(enrolled.contains_key("project_list"));
    assert!(!enrolled.contains_key("project_create"));
}

async fn await_stdio_shutdown(
    mut child: tokio::process::Child,
    broker: Option<tokio::task::JoinHandle<()>>,
) {
    assert!(
        timeout(Duration::from_secs(5), child.wait())
            .await
            .expect("shim exit deadline")
            .unwrap()
            .success()
    );
    if let Some(task) = broker {
        timeout(Duration::from_secs(5), task)
            .await
            .expect("broker exit deadline")
            .unwrap();
    }
}

async fn setup_machine(server: &Assembly) -> Machine {
    let material =
        EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &SystemRandom::new())
            .unwrap();
    let fixture_key = Key::from_pkcs8(material.as_ref());
    let attestor = Attestor::from_pkcs8(material.as_ref()).unwrap();
    let target = fixture_key.target("stdio-setup-machine", KeyPurpose::MachineAttestation);
    let machine = MachineApproval {
        host: None,
        providers: ["codex".into()].into(),
        workspaces: Vec::new(),
    };
    let purpose = EnrollmentPurpose::MachineEnroll;
    let arguments = json!({"purpose":purpose,"target":target,"machine":machine});
    let owner = &server.db.owner;
    let signed = sign_command(
        &server.db,
        "POST /v1/auth/machines/enrollments",
        None,
        &arguments,
    )
    .await;
    let approval = server
        .db
        .service
        .approve_enrollment(
            &owner.access_token,
            signed.mutation(),
            target,
            Some(machine),
            purpose,
        )
        .await
        .unwrap()
        .1
        .unwrap();
    let identity = server.db.store.identity();
    let installation = Installation {
        server_id: identity.server_id,
        incarnation: identity.incarnation,
    };
    let credential = pair(
        &server.db.service,
        Audience::Machine,
        &approval,
        &fixture_key,
    )
    .await;
    Machine::resume(
        server.command_client(),
        &server.origin,
        installation,
        attestor,
        serde_json::to_value(credential).unwrap(),
    )
    .unwrap()
}

async fn setup_broker(
    socket: UnixStream,
    mut machine: Machine,
    binding: BrokerBinding,
    workspace: &str,
) {
    let (input, mut output) = socket.into_split();
    let mut input = BufReader::new(input);
    let hello = checklist_client::commands::mcp::channel::read_value(&mut input)
        .await
        .unwrap();
    assert_eq!(hello, json!({"origin":machine.origin()}));
    serve_with_workspace(
        &mut machine,
        &binding,
        Some(workspace),
        &mut input,
        &mut output,
        async |_| Ok(None),
    )
    .await
    .unwrap();
}

async fn broker(origin: String, socket: UnixStream, mut transport: Mcp) {
    let (read, mut write) = socket.into_split();
    let mut lines = BufReader::new(read).lines();
    let hello: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(hello, json!({"origin":origin}));
    write.write_all(b"{\"ready\":true}\n").await.unwrap();
    while let Some(line) = lines.next_line().await.unwrap() {
        let call: Value = serde_json::from_str(&line).expect("shim broker request");
        let reply = transport.exchange(call).await;
        write
            .write_all(format!("{reply}\n").as_bytes())
            .await
            .unwrap();
    }
}

async fn exchange(
    input: &mut ChildStdin,
    output: &mut BufReader<ChildStdout>,
    request: Value,
) -> Value {
    input
        .write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
    let mut line = Vec::new();
    let mut bounded = output.take(FRAME_BYTES as u64 + 1);
    let length = timeout(
        Duration::from_secs(10),
        bounded.read_until(b'\n', &mut line),
    )
    .await
    .expect("shim JSON-RPC response deadline")
    .unwrap();
    assert!(
        length <= FRAME_BYTES && line.last() == Some(&b'\n'),
        "missing or oversized shim frame"
    );
    let reply: Value = serde_json::from_slice(&line).expect("shim JSON-RPC response");
    assert_eq!(reply["id"], request["id"]);
    reply
}
