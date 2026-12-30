use crate::{
    assembly::{Assembly, binding, response_bytes, send},
    identity_fixture::{Key, PROJECT},
    linked_round::{linked_draft, owner, round_state},
    review_evidence::independent_pass_input,
    steps::{approve_binding, project_query, rows, run, text},
    tickets::{queued_ticket, seed_project},
    work_support::{CAPS, claim_args, claim_authority, status},
};
use checklist_client::commands::{
    Attestor, Installation, Machine,
    mcp::channel::{
        ChannelOptions, SourceCapture, StagedFile, dispatch_acknowledgment, dispatched_command,
        read_value, serve_with_workspace_and_source, stamp_deadline, write_frame,
    },
};
use checklist_domain::identity::{BrokerBinding, Digest, Envelope};
use checklist_store_identity::Credentials;
use reqwest::{Method, StatusCode, header};
use ring::{
    rand::SystemRandom,
    signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair},
};
use serde_json::{Value, json};
use std::{
    env,
    fs::{self, File},
    io,
    path::PathBuf,
    sync::Arc,
    time::Duration,
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::{
    io::{BufReader, DuplexStream, ReadHalf, WriteHalf},
    task::JoinHandle,
    time::{Instant, sleep, timeout},
};
use uuid::Uuid;

#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "needs L2: Linux capture fixture, assembled HTTPS, PostgreSQL and Garage"
)]
async fn s1_agent_work_cycle() {
    let artifact: Value = serde_json::from_slice(&capture_file("6d-source.json"))
        .expect("S1 requires valid JSON from the 6D Linux native capture fixture");
    let archive = capture_file("6d-source.archive");
    let server = Assembly::start().await;
    seed_project(&server).await;
    let ticket = queued_ticket(&server, "W2 source evidence").await;
    let round = linked_draft(&server, &ticket).await;
    let mut broker = Broker::start(&server, &artifact).await;
    let claim = broker.call("work_claim", claim_args(&ticket, 1)).await;
    assert_eq!(claim["phase"], "implementation");
    assert_eq!(status(&server, &ticket).await, "active");

    let session = text(&claim, "session_id");
    let note = note_to_holder(&server, &mut broker, session, &ticket).await;
    let (submitted, captured) =
        capture_and_submit(&mut broker, &claim, &ticket, &artifact["capture"]["sha256"]).await;
    assert_eq!(status(&server, &ticket).await, "review");
    let reviewer = enroll_reviewer(&server).await;
    assert_ne!(reviewer.issuer_id, session);
    independently_review(&server, &reviewer, &ticket, &submitted, &captured, &archive).await;
    assert_eq!(status(&server, &ticket).await, "done");

    wait_for_terminal_media(&server, &round).await;
    let historical = received_note(&server, session, &note).await;
    assert_eq!(historical["task_id"], ticket);
    assert_eq!(historical["ticket_status_category"], "done");
    assert_eq!(historical["received"], true);
    assert_eq!(historical["text_preview"], "W2 evidence reminder");
}

async fn note_to_holder(
    server: &Assembly,
    broker: &mut Broker,
    session: &str,
    ticket: &str,
) -> Value {
    let roster = project_query(
        server,
        &server.db.owner,
        "/v1/agents",
        &[("machine_id", "w2-linux-broker")],
    )
    .await;
    assert!(
        rows(&roster, "items")
            .iter()
            .any(|row| row["session_id"] == session)
    );
    let destination = project_query(
        server,
        &server.db.owner,
        &format!("/v1/agents/{session}/received"),
        &[],
    )
    .await;
    let generation = text(&destination["send_target"], "recipient_generation");
    let note = owner(server, "message_send", json!({
        "task_id":ticket, "body":"W2 evidence reminder",
        "recipient":{"kind":"session","session_id":session}, "expected_recipient_generation":generation,
    })).await;
    assert_eq!(note["deliveries"][0]["recipient_session_id"], session);
    let visible = received_note(server, session, &note).await;
    assert_eq!(visible["ticket_status_category"], "active");
    assert_eq!(visible["received"], false);
    let ack = broker
        .call(
            "message_ack",
            json!({"delivery_id":note["deliveries"][0]["id"]}),
        )
        .await;
    assert_eq!(ack["state"], "acknowledged");
    assert_eq!(
        received_note(server, session, &note).await["received"],
        true
    );
    note
}

async fn received_note(server: &Assembly, session: &str, note: &Value) -> Value {
    let page = project_query(
        server,
        &server.db.owner,
        &format!("/v1/agents/{session}/received"),
        &[],
    )
    .await;
    rows(&page, "items")
        .iter()
        .find(|row| row["message_id"] == note["id"])
        .expect("the exact delivery is visible to the owner")
        .clone()
}

async fn capture_and_submit(
    broker: &mut Broker,
    claim: &Value,
    ticket: &str,
    capture_digest: &Value,
) -> (Value, Value) {
    let captured = broker.call("work_source_capture", json!({
        "task_id":ticket, "attempt_id":claim["id"], "ticket_revision":claim["task"]["revision"],
        "attempt_revision":claim["revision"],
    })).await;
    assert!(capture_digest.is_string());
    assert_eq!(&captured["sha256"], capture_digest);
    assert!(captured["capture_id"].is_string());
    let mut proposal = claim_authority(claim);
    proposal["task_id"] = json!(ticket);
    proposal["expected_revision"] = claim["task"]["revision"].clone();
    proposal["acceptance_revision"] = json!(1);
    proposal["evidence_manifest"] = json!({
        "kind":"source", "source_capture":{"capture_id":captured["capture_id"], "sha256":captured["sha256"]},
    });
    let submitted = broker.call("work_submit", proposal).await;
    assert!(submitted["manifest_id"].is_string());
    (submitted, captured)
}

async fn enroll_reviewer(server: &Assembly) -> Credentials {
    let mut capabilities = CAPS.to_vec();
    capabilities.extend(["attachment_read", "attachment_read_release"]);
    let (key, machine) = server
        .approve_machine("w2-independent-review", None, &capabilities)
        .await;
    server
        .enroll(
            &machine,
            &key,
            &binding("reviewer", "w2-independent-review", &capabilities),
        )
        .await
}

async fn independently_review(
    server: &Assembly,
    reviewer: &Credentials,
    ticket: &str,
    submission: &Value,
    captured: &Value,
    archive: &[u8],
) {
    let manifest = text(submission, "manifest_id");
    let request: String = sqlx::query_scalar(
        "SELECT id::text FROM checklist.review_requests WHERE project_id=$1 AND task_id=$2
         AND manifest_id=$3 AND gate='review' AND state='queued'",
    )
    .bind(PROJECT)
    .bind(ticket)
    .bind(manifest)
    .fetch_one(&server.db.pool)
    .await
    .unwrap();
    let claim = run(
        server,
        reviewer,
        "work_claim",
        json!({
            "task_id":ticket, "expected_revision":submission["task"]["revision"], "phase":"review",
            "review_request_id":request, "target_manifest_id":manifest, "gate":"review",
        }),
    )
    .await;
    assert_eq!(claim["session_id"], reviewer.issuer_id);
    let context = project_query(
        server,
        reviewer,
        &format!("/v1/projects/{PROJECT}/review-requests/{request}/context"),
        &[
            ("task_id", ticket),
            ("target_manifest_id", manifest),
            ("gate", "review"),
        ],
    )
    .await;
    let source = &context["target_manifest"]["evidence"]["source_capture"];
    assert_eq!(source["capture_id"], captured["capture_id"]);
    assert_eq!(source["sha256"], captured["sha256"]);
    inspect_archive(server, reviewer, source, archive).await;
    let mut verdict =
        independent_pass_input(server, reviewer, ticket, &request, manifest, &claim).await;
    cite_source(source, &mut verdict["review_assessment"]);
    let result = run(server, reviewer, "review_record", verdict).await;
    assert_eq!(result["completion"]["completed"], true);
}

async fn inspect_archive(
    server: &Assembly,
    reviewer: &Credentials,
    source: &Value,
    archive: &[u8],
) {
    let lease = run(
        server,
        reviewer,
        "attachment_read",
        json!({
            "attachment_id":source["archive_attachment_id"], "representation":"original",
            "object_version":source["archive_object_version"],
        }),
    )
    .await;
    assert_eq!(lease["object_version"], source["archive_object_version"]);
    let get = send(server.transfer(Method::GET, &lease["transfer"])).await;
    assert_eq!(get.status(), StatusCode::PARTIAL_CONTENT);
    let size = archive.len();
    assert!(size > 0, "the native capture archive must contain bytes");
    assert_eq!(
        get.headers()[header::CONTENT_RANGE],
        format!("bytes 0-{}/{size}", size - 1)
    );
    let bytes = response_bytes(get).await;
    assert_eq!(json!(Digest::hash(&bytes)), source["archive_sha256"]);
    assert_eq!(bytes, archive);
    run(
        server,
        reviewer,
        "attachment_read_release",
        json!({"read_hold_id":lease["read_hold_id"]}),
    )
    .await;
}

fn cite_source(source: &Value, assessment: &mut Value) {
    let archive = json!({"source_capture_id":source["capture_id"], "sha256":source["sha256"]});
    assert_eq!(
        assessment["instruction_coverage"][0]["link_chain"][1]["target"],
        "manual/rules.md"
    );
    assessment["evidence_refs"]
        .as_array_mut()
        .unwrap()
        .push(archive.clone());
    assessment["additional_requirements"] = json!([{
        "requirement":"Inspect the captured project instructions", "source":"AGENTS.md",
        "result":"pass", "rationale":"Read the exact verified archive and resolved instruction link chain.",
        "evidence_refs":[archive],
    }]);
}

async fn wait_for_terminal_media(server: &Assembly, round: &Value) {
    timeout(Duration::from_secs(15), async {
        while round_state(server, round).await != "archived" {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("terminal media worker archived the linked draft");
    let visible = project_query(
        server,
        &server.db.owner,
        "/v1/queries/media_round_header",
        &[("round_id", text(round, "id"))],
    )
    .await;
    assert_eq!(visible["state"], "archived");
}

struct Broker {
    read: BufReader<ReadHalf<DuplexStream>>,
    write: WriteHalf<DuplexStream>,
    task: JoinHandle<io::Result<()>>,
}

impl Broker {
    async fn start(server: &Assembly, artifact: &Value) -> Self {
        let mut binding: BrokerBinding =
            serde_json::from_value(artifact["binding"].clone()).unwrap();
        binding.capabilities = [
            "work_claim",
            "work_submit",
            "attachment_add",
            "task_get",
            "session_inbox",
            "message_ack",
        ]
        .map(str::to_owned)
        .into();
        assert_eq!(binding.binding_scope, "codex_cli");
        let (mut machine, capture) =
            fixture_machine(server, &binding, artifact["capture"].clone()).await;
        let (client, host) = tokio::io::duplex(32 * 1024);
        let (read, write) = tokio::io::split(client);
        let (host_read, mut host_write) = tokio::io::split(host);
        let task = tokio::spawn(async move {
            serve_with_workspace_and_source(
                &mut machine,
                &binding,
                &mut BufReader::new(host_read),
                &mut host_write,
                async |_| Ok(None),
                ChannelOptions {
                    verified_workspace: Some("synthetic-6d-workspace"),
                    source: Some(capture),
                },
            )
            .await
        });
        let mut broker = Self {
            read: BufReader::new(read),
            write,
            task,
        };
        assert_eq!(broker.frame().await, json!({"ready":true}));
        broker.verify_protocol().await;
        broker
    }

    async fn verify_protocol(&mut self) {
        // The private broker uses modern per-request HTTP metadata; legacy
        // initialize negotiation belongs to the stdio compatibility boundary.
        let ping = self
            .exchange(json!({"jsonrpc":"2.0","id":"ping","method":"ping"}))
            .await;
        assert_eq!(ping, json!({"jsonrpc":"2.0","id":"ping","result":{}}));
        let catalog = self
            .exchange(json!({"jsonrpc":"2.0","id":"catalog","method":"tools/list"}))
            .await;
        assert!(
            rows(&catalog["result"], "tools")
                .iter()
                .any(|tool| tool["name"] == "work_source_capture"),
            "the verified Git workspace exposes its broker capture tool: {catalog}"
        );
    }

    async fn frame(&mut self) -> Value {
        timeout(Duration::from_secs(45), read_value(&mut self.read))
            .await
            .expect("bounded broker frame")
            .expect("broker frame")
    }

    async fn exchange(&mut self, mut request: Value) -> Value {
        stamp_deadline(&mut request, Instant::now() + Duration::from_secs(40)).unwrap();
        write_frame(&mut self.write, &request).await.unwrap();
        let mut frame = self.frame().await;
        if let Some(command) = dispatched_command(&frame, &request["id"]).unwrap() {
            let ack = dispatch_acknowledgment(&request["id"], command);
            write_frame(&mut self.write, &ack).await.unwrap();
            frame = self.frame().await;
        }
        assert_eq!(frame["id"], request["id"]);
        frame
    }
    async fn call(&mut self, method: &str, mut args: Value) -> Value {
        args["project_id"] = json!(PROJECT);
        let reply = self
            .exchange(
                json!({"jsonrpc":"2.0","id":Uuid::new_v4(),"method":"tools/call",
            "params":{"name":method,"arguments":args}}),
            )
            .await;
        let result = &reply["result"];
        assert_eq!(
            result["isError"], false,
            "{method}: {} / {}",
            reply["error"]["code"], result["structuredContent"]["code"]
        );
        let content = &result["structuredContent"];
        assert!(!content["data"].is_null(), "{method} returned no data");
        content["data"].clone()
    }
}

impl Drop for Broker {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn capture_root() -> PathBuf {
    env::var_os("CHECKLIST_6D_SCRATCH")
        .expect("S1 requires CHECKLIST_6D_SCRATCH from the 6D Linux native capture fixture")
        .into()
}

fn capture_file(name: &str) -> Vec<u8> {
    let path = capture_root().join(name);
    fs::read(&path).unwrap_or_else(|error| {
        panic!(
            "S1 requires {} from the 6D Linux native capture fixture: {error}",
            path.display()
        )
    })
}

async fn fixture_machine(
    server: &Assembly,
    binding: &BrokerBinding,
    details: Value,
) -> (Machine, Arc<Capture>) {
    let document =
        EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &SystemRandom::new())
            .unwrap();
    let key = Key::from_pkcs8(document.as_ref());
    let credentials = approve_binding(server, &key, "w2-linux-broker", binding).await;
    let identity = server.db.store.identity();
    let installation = Installation {
        server_id: identity.server_id,
        incarnation: identity.incarnation,
    };
    let client = server.command_client();
    let origin = client.origin().to_owned();
    let machine = Machine::resume(
        client,
        &origin,
        installation,
        Attestor::from_pkcs8(document.as_ref()).unwrap(),
        serde_json::to_value(&credentials).unwrap(),
    )
    .unwrap();
    (
        machine,
        Arc::new(Capture {
            installation,
            origin,
            credentials,
            key,
            details,
        }),
    )
}

struct Capture {
    installation: Installation,
    origin: String,
    credentials: Credentials,
    key: Key,
    details: Value,
}

impl SourceCapture for Capture {
    fn stage(&self, paths: &[String], _: Instant) -> io::Result<(StagedFile, Value)> {
        assert!(paths.is_empty());
        Ok((
            File::open(capture_root().join("6d-source.archive"))?.into(),
            self.details.clone(),
        ))
    }

    fn verify_launch(&self) -> io::Result<()> {
        // The 6D fixture generator already verified the pinned synthetic Git launch.
        Ok(())
    }

    fn sign(&self, project: &str, command: Uuid, proof: &str, report: Value) -> io::Result<Value> {
        let expires_at = (OffsetDateTime::now_utc().replace_nanosecond(0).unwrap()
            + time::Duration::seconds(30))
        .format(&Rfc3339)
        .unwrap();
        let envelope = Envelope {
            v: 1,
            purpose: "source_capture".into(),
            server_id: self.installation.server_id,
            incarnation: self.installation.incarnation,
            origin: self.origin.clone(),
            issuer_id: self.credentials.issuer_id.clone(),
            issuer_generation: self.credentials.issuer_generation.clone(),
            challenge_id: command,
            challenge_nonce: proof.strip_prefix("v1.").unwrap().into(),
            expires_at: expires_at.clone(),
            method: "source_capture_register".into(),
            project_id: Some(project.into()),
            command_id: command,
            payload_sha256: Digest::canonical(&report).unwrap(),
        };
        Ok(
            json!({"report":report,"expires_at":expires_at,"signature":self.key.wire_signature(&envelope)}),
        )
    }
}
