use super::{
    icon_upload::FINDER,
    tickets::{queued_ticket, seed_project},
};
use crate::{
    assembly::{Assembly, binding},
    identity_fixture::{Key, PROJECT, machine_approval},
};
use checklist_client::commands::{
    Attestor, BrokerBinding, Installation, Machine,
    mcp::channel::{self, BrokerIo, ChannelOptions, SharedEnrollment, SourceCapture, StagedFile},
};
use checklist_domain::identity::{Digest, Permission};
use ring::{
    rand::SystemRandom,
    signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair},
};
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncBufRead, AsyncWrite, BufReader},
    time::{Instant, timeout},
};
use uuid::Uuid;

// MCP receipt tools use the project_list capability. Receipt reads also
// check the principal, scope and live capability of the original command.
const CAPS: &[&str] = &["attachment_add", "project_icon_import", "project_list"];
const NOTES: &[u8] = b"W3c workspace attachment fixture";

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "needs L2: Mac broker channel and scoped uploads"
)]
async fn mac_scope_broker_stages_local_assets() {
    timeout(Duration::from_secs(90), exercise("codex_desktop", false))
        .await
        .unwrap();
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "needs L2: Linux broker channel and scoped uploads"
)]
async fn linux_scope_broker_stages_local_assets() {
    timeout(Duration::from_secs(90), exercise("codex_cli", false))
        .await
        .unwrap();
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "needs L2: revoke after shim acknowledgment"
)]
async fn revoked_binding_after_dispatch_ack_refuses_the_final_command() {
    timeout(Duration::from_secs(90), exercise("codex_desktop", true))
        .await
        .unwrap();
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "needs L2: container shared enrollment and scoped uploads"
)]
async fn container_scope_shared_enrollment_stages_local_assets() {
    timeout(Duration::from_secs(90), exercise_shared("codex_container"))
        .await
        .unwrap();
}

struct Setup {
    server: Assembly,
    ticket: String,
    source: Arc<Files>,
    native: BrokerBinding,
    machine: Machine,
}

async fn setup(scope: &str) -> Setup {
    let server = Assembly::start().await;
    seed_project(&server).await;
    // The shared fixture starts owner-only. These brokers exercise allowed agent edits.
    sqlx::query("UPDATE checklist.projects SET agent_rule_changes='allowed' WHERE id=$1")
        .bind(PROJECT)
        .execute(&server.db.pool)
        .await
        .unwrap();
    let ticket = queued_ticket(&server, "W3c broker attachments").await;
    let source = Arc::new(Files::new(&server));
    let mut native = binding("worker", &Uuid::new_v4().to_string(), CAPS);
    native.binding_scope = scope.to_owned();
    let machine = machine(&server, scope).await;
    Setup {
        server,
        ticket,
        source,
        native,
        machine,
    }
}

fn current(source: &Files) -> io::Result<Option<Value>> {
    source
        .current
        .load(Ordering::Acquire)
        .then_some(None)
        .ok_or_else(|| io::Error::other("synthetic supervisor lost the binding"))
}

async fn exercise(scope: &str, revoke_after_ack: bool) {
    let Setup {
        server,
        ticket,
        source,
        native,
        mut machine,
    } = setup(scope).await;
    let (broker, peer) = tokio::io::duplex(64 * 1024);
    let verify = async |_| current(&source);
    let run = async {
        let (read, mut write) = tokio::io::split(broker);
        let mut read = BufReader::new(read);
        channel::serve_with_workspace_and_source(
            &mut machine,
            &native,
            &mut read,
            &mut write,
            verify,
            ChannelOptions {
                verified_workspace: server.directory.to_str(),
                source: Some(source.clone()),
            },
        )
        .await
    };
    let requests = async {
        peer_commands(peer, &ticket, &source, revoke_after_ack).await;
        Ok(())
    };
    tokio::try_join!(run, requests).expect("broker asset exchange");
    assert_assets(&server, &ticket, 3 + i64::from(revoke_after_ack)).await;
}

/// The container host path: one `SharedEnrollment` with the host's file stager.
async fn exercise_shared(scope: &str) {
    let mut setup = setup(scope).await;
    let (broker, peer) = tokio::io::duplex(64 * 1024);
    let run = async {
        let (read, mut write) = tokio::io::split(broker);
        let mut read = BufReader::new(read);
        let source: Arc<dyn SourceCapture> = setup.source.clone();
        shared_broker(
            &mut setup.machine,
            &setup.native,
            source,
            &setup.source,
            (&mut read, &mut write),
        )
        .await
    };
    let requests = async {
        peer_commands(peer, &setup.ticket, &setup.source, false).await;
        Ok(())
    };
    tokio::try_join!(run, requests).expect("shared broker asset exchange");
    assert_assets(&setup.server, &setup.ticket, 3).await;
}

async fn shared_broker(
    machine: &mut Machine,
    native: &BrokerBinding,
    source: Arc<dyn SourceCapture>,
    files: &Files,
    (read, write): (
        &mut (impl AsyncBufRead + Unpin),
        &mut (impl AsyncWrite + Unpin),
    ),
) -> io::Result<()> {
    let mut verify = async |_| current(files);
    let mut session = SharedEnrollment::enroll(machine, native, &mut verify, Some(source))
        .await
        .map_err(|error| io::Error::other(error.to_string()))?;
    session
        .discover(&mut verify)
        .await
        .ok_or_else(|| io::Error::other("shared tool discovery"))?;
    let mut io = BrokerIo::new(read, write);
    io.reply(&json!({"ready":true})).await?;
    while let Some(request) = io.next_request().await? {
        let deadline = channel::broker_deadline(&request)
            .ok_or_else(|| io::Error::other("request without a deadline"))?;
        let verify = async |_| current(files);
        let Some((reply, _)) = session
            .exchange(machine, &mut io, verify, request, deadline)
            .await?
        else {
            return Ok(());
        };
        io.reply(&reply).await?;
    }
    Ok(())
}

async fn assert_assets(server: &Assembly, ticket: &str, expected_objects: i64) {
    let objects: i64 =
        sqlx::query_scalar("SELECT count(*) FROM checklist.objects WHERE project_id=$1")
            .bind(PROJECT)
            .fetch_one(&server.db.pool)
            .await
            .unwrap();
    assert_eq!(objects, expected_objects);
    let attachments: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.attachments WHERE project_id=$1 AND task_id=$2",
    )
    .bind(PROJECT)
    .bind(ticket)
    .fetch_one(&server.db.pool)
    .await
    .unwrap();
    assert_eq!(
        attachments, 2,
        "the refused selector must never add an attachment"
    );
}

async fn machine(server: &Assembly, scope: &str) -> Machine {
    let key = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &SystemRandom::new())
        .unwrap();
    let mut approval = machine_approval(Permission::Write);
    approval.workspaces[0].binding_scope = scope.into();
    approval.workspaces[0].capabilities = CAPS.iter().map(|cap| (*cap).into()).collect();
    let credentials = server
        .db
        .enroll_approved_machine("w3c-fixture", &Key::from_pkcs8(key.as_ref()), approval)
        .await;
    let identity = server.db.store.identity();
    Machine::resume(
        server.command_client(),
        &server.origin,
        Installation {
            server_id: identity.server_id,
            incarnation: identity.incarnation,
        },
        Attestor::from_pkcs8(key.as_ref()).unwrap(),
        json!(credentials),
    )
    .unwrap()
}

async fn peer_commands(
    peer: tokio::io::DuplexStream,
    ticket: &str,
    source: &Files,
    revoke_after_ack: bool,
) {
    let (read, mut write) = tokio::io::split(peer);
    let mut read = BufReader::new(read);
    assert_eq!(
        channel::read_value(&mut read).await.unwrap(),
        json!({"ready":true})
    );
    let select = [
        json!({"path":"notes.txt"}),
        json!({"source":{"kind":"workspace_file","path":"notes.txt"}}),
    ];
    for (index, mut arguments) in select.into_iter().enumerate() {
        arguments["task_id"] = json!(ticket);
        arguments["project_id"] = json!(PROJECT);
        let id = index * 2 + 1;
        let result = call(&mut read, &mut write, id, "attachment_add", arguments).await;
        let outcome = terminal(&mut read, &mut write, id + 1, result).await;
        assert_eq!(outcome["data"]["task_id"], ticket, "{outcome}");
        assert_eq!(outcome["data"]["sha256"], json!(Digest::hash(NOTES)));
    }
    let result = call(
        &mut read,
        &mut write,
        5,
        "project_icon_import",
        json!({
            "project_id": PROJECT, "path":"finder.png", "expected_revision":1,
        }),
    )
    .await;
    assert_eq!(result["command_outcome"], "accepted", "{result}");
    let outcome = terminal(&mut read, &mut write, 6, result).await;
    assert_eq!(outcome["data"]["icon_asset"]["width"], 256, "{outcome}");
    assert_ne!(
        outcome["data"]["icon_asset"]["sha256"],
        json!(Digest::hash(FINDER))
    );
    assert_revoked_binding(&mut read, &mut write, ticket, source, revoke_after_ack).await;
}

async fn assert_revoked_binding(
    read: &mut (impl AsyncBufRead + Unpin),
    write: &mut (impl AsyncWrite + Unpin),
    ticket: &str,
    source: &Files,
    revoke_after_ack: bool,
) {
    let path = if revoke_after_ack {
        "notes.txt"
    } else {
        "revoked.txt"
    };
    let refused = exchange(
        read,
        write,
        7,
        "attachment_add",
        json!({"project_id":PROJECT, "task_id":ticket, "path":path}),
        || {
            assert!(
                revoke_after_ack,
                "pre-upload refusal must arrive before dispatch"
            );
            source.current.store(false, Ordering::Release);
        },
    )
    .await;
    assert_eq!(
        refused["result"]["structuredContent"]["error"]["code"],
        "FILE_ACCESS_REQUIRED"
    );
}

async fn terminal(
    read: &mut (impl AsyncBufRead + Unpin),
    write: &mut (impl AsyncWrite + Unpin),
    id: usize,
    receipt: Value,
) -> Value {
    if receipt["command_outcome"] == "accepted" {
        let operation = receipt["operation_id"]
            .as_str()
            .expect("accepted broker command has an operation ID");
        let result = call(
            read,
            write,
            id,
            "operation_wait",
            json!({
                "project_id":PROJECT, "operation_id":operation, "timeout_seconds":30,
            }),
        )
        .await;
        assert_eq!(result["command_id"], receipt["command_id"]);
        assert_eq!(result["operation_id"], operation);
        assert_eq!(result["command_outcome"], "succeeded");
        return result;
    }
    receipt
}

async fn call(
    read: &mut (impl AsyncBufRead + Unpin),
    write: &mut (impl AsyncWrite + Unpin),
    id: usize,
    name: &str,
    arguments: Value,
) -> Value {
    let mut reply = exchange(read, write, id, name, arguments, || {}).await;
    assert_eq!(reply["result"]["isError"], false, "{name}: {reply}");
    reply["result"]["structuredContent"].take()
}

async fn exchange(
    read: &mut (impl AsyncBufRead + Unpin),
    write: &mut (impl AsyncWrite + Unpin),
    id: usize,
    name: &str,
    arguments: Value,
    after_notice: impl FnOnce(),
) -> Value {
    let id = json!(id);
    let mut frame = json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":name,"arguments":arguments}});
    channel::stamp_deadline(&mut frame, Instant::now() + Duration::from_secs(40)).unwrap();
    channel::write_frame(write, &frame).await.unwrap();
    let mut reply = channel::read_value(read).await.unwrap();
    if let Some(command) = channel::dispatched_command(&reply, &id).unwrap() {
        after_notice();
        channel::write_frame(write, &channel::dispatch_acknowledgment(&id, command))
            .await
            .unwrap();
        reply = channel::read_value(read).await.unwrap();
    }
    reply
}

/// Only the byte source is synthetic. The verified-descriptor implementation
/// has platform-specific L1 fixtures in checklist-cli-capture.
struct Files {
    directory: PathBuf,
    current: AtomicBool,
}

impl Files {
    fn new(server: &Assembly) -> Self {
        fs::write(server.directory.join("notes.txt"), NOTES).unwrap();
        fs::write(server.directory.join("finder.png"), FINDER).unwrap();
        Self {
            directory: server.directory.clone(),
            current: AtomicBool::new(true),
        }
    }
}

impl SourceCapture for Files {
    fn git_capture_available(&self) -> bool {
        false
    }

    fn verify_launch(&self) -> io::Result<()> {
        Ok(())
    }

    fn stage_file(
        &self,
        path: &str,
        limit: u64,
        _: Instant,
    ) -> io::Result<(StagedFile, u64, String)> {
        let bytes = match path {
            "notes.txt" | "revoked.txt" => NOTES,
            "finder.png" => FINDER,
            _ => return Err(io::Error::other("SOURCE_PATH_OUTSIDE_SCOPE")),
        };
        if path == "revoked.txt" {
            self.current.store(false, Ordering::Release);
        }
        let size = bytes.len() as u64;
        assert!(size <= limit);
        Ok((
            File::open(self.directory.join(if path == "revoked.txt" {
                "notes.txt"
            } else {
                path
            }))?
            .into(),
            size,
            Digest::hash(bytes).to_string(),
        ))
    }
}
