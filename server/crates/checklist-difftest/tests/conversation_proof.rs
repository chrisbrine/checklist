#[path = "conversation_proof/codex.rs"]
mod codex;
#[path = "conversation_proof/collision.rs"]
mod collision;
#[path = "identity/fixtures.rs"]
pub mod fixtures;
#[path = "conversation_proof/pending.rs"]
mod pending;

use axum::{
    Json,
    http::Extensions,
    response::{IntoResponse, Response},
};
use checklist_client::commands::mcp::channel::CONVERSATION_PROOF_TOOL;
use checklist_domain::identity::{
    Audience, BrokerBinding, ConversationProofTarget, Digest, Envelope, Permission, encode_secret,
};
use checklist_store_identity::Credentials;
use checklist_store_runtime::identity::AgentEnroll;
use fixtures::{Fixture, Key, MACHINE_ID, error_code, machine_approval, native_binding};
use pending::{PendingConversationProof, open};
use serde_json::{Value, json};
use std::{io, time::Duration};
use tokio::time::Instant;
use uuid::Uuid;

const TEST_KEY: [u8; 32] = [91; 32];
const APP_WORKSPACE: (u64, u64) = (u64::MAX, 2);

fn test_envelope() -> Envelope {
    Envelope {
        v: 1,
        purpose: "agent_enroll".into(),
        server_id: Uuid::new_v4(),
        incarnation: Uuid::new_v4(),
        origin: "https://proof.test".into(),
        issuer_id: MACHINE_ID.into(),
        issuer_generation: "1".into(),
        challenge_id: Uuid::new_v4(),
        challenge_nonce: encode_secret(&[7; 32]),
        expires_at: "2026-12-04T03:00:00Z".into(),
        method: "POST /v1/auth/agents/enroll".into(),
        project_id: None,
        command_id: Uuid::nil(),
        payload_sha256: Digest::hash(b"fixture candidate and grants"),
    }
}

fn proof_response(mut envelope: Envelope) -> Value {
    let sealed = envelope.seal_conversation_proof(&TEST_KEY).unwrap();
    assert!(envelope.challenge_nonce.is_empty());
    json!({"envelope":envelope,"sealed_challenge":sealed})
}

fn as_reply(sealed: &str) -> String {
    format!(
        "{}\n",
        json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
            "name":CONVERSATION_PROOF_TOOL,"arguments":{"sealed_challenge":sealed}
        }})
    )
}

fn pending(response: Value) -> PendingConversationProof {
    PendingConversationProof::new(response, TEST_KEY, Instant::now() + Duration::from_secs(60))
        .unwrap()
}

#[tokio::test]
async fn conversation_proof_local_exact_recipient_and_separate_receipt() {
    let envelope = test_envelope();
    let proof = pending(proof_response(envelope.clone()));
    let call = as_reply(proof.sealed_challenge());
    assert!(!call.contains(&envelope.challenge_nonce));
    assert!(!call.contains(&encode_secret(&TEST_KEY)));
    let (id, opened) = proof
        .accept_reply(&mut call.as_bytes(), async || Ok(()))
        .await
        .unwrap();
    assert_eq!(id, json!(1));
    assert_eq!(opened.message().unwrap(), envelope.message().unwrap());

    let proof = pending(proof_response(envelope));
    let call = as_reply(proof.sealed_challenge());
    let denied = proof
        .accept_reply(&mut call.as_bytes(), async || {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "wrong pinned peer or native target",
            ))
        })
        .await;
    assert!(matches!(denied, Err(error) if error.kind() == io::ErrorKind::PermissionDenied));
}

#[tokio::test]
async fn conversation_proof_local_copied_challenge_refuses_sibling_and_other_attempts() {
    let target = proof_response(test_envelope());
    let copied = target["sealed_challenge"].as_str().unwrap();
    let mut sibling = proof_response(test_envelope());
    let call = as_reply(copied);
    let denied = pending(sibling.clone())
        .accept_reply(&mut call.as_bytes(), async || {
            panic!("a copied value must not reach delivery verification")
        })
        .await;
    assert!(denied.is_err());

    sibling["sealed_challenge"] = json!(copied);
    let denied = pending(sibling)
        .accept_reply(&mut call.as_bytes(), async || Ok(()))
        .await;
    assert!(denied.is_err());
}

#[tokio::test]
async fn conversation_proof_local_expiry_eof_and_fixed_reply_schema() {
    let response = proof_response(test_envelope());
    let sealed = response["sealed_challenge"].as_str().unwrap();
    let call = as_reply(sealed);
    let malformed = [
        String::new(),
        call.replace("tools/call", "tools/list"),
        call.replace(CONVERSATION_PROOF_TOOL, "message_ack"),
        call.replace("\"id\":1", "\"id\":null"),
        call.replace("\"id\":1", "\"id\":0,\"id\":1"),
        call.replace(
            "\"sealed_challenge\"",
            "\"thread\":\"claimed\",\"sealed_challenge\"",
        ),
        format!("{}\n", "x".repeat(1025)),
    ];
    for candidate in malformed {
        check_malformed_reply(&response, &candidate).await;
    }
    let expired = PendingConversationProof::new(response, TEST_KEY, Instant::now()).unwrap();
    let denied = expired
        .accept_reply(&mut call.as_bytes(), async || {
            panic!("an expired attempt must not reach delivery verification")
        })
        .await;
    assert!(matches!(denied, Err(error) if error.kind() == io::ErrorKind::TimedOut));
}

async fn check_malformed_reply(response: &Value, candidate: &str) {
    let result = pending(response.clone())
        .accept_reply(&mut candidate.as_bytes(), async || {
            panic!("malformed input must not reach delivery verification")
        })
        .await;
    assert!(result.is_err());
}

fn claude_binding() -> BrokerBinding {
    BrokerBinding {
        provider: "claude".into(),
        binding_scope: "claude_desktop".into(),
        conversation: worker_generation(1).to_string(),
        ..native_binding()
    }
}

fn worker_generation(id: u8) -> Uuid {
    uuid::Builder::from_custom_bytes([id; 16]).into_uuid()
}

fn target(worker_generation: Uuid) -> ConversationProofTarget {
    ConversationProofTarget {
        worker_generation,
        channel_pin: Digest::hash(b"pinned channel"),
        native_target: Digest::hash(b"native target"),
        delivery_attempt: Uuid::new_v4(),
        reported_uuid: None,
        signed_location: None,
    }
}

#[test]
fn conversation_proof_local_bad_route_or_grant_and_reported_location_is_display_only() {
    let binding = claude_binding();
    let target = target(worker_generation(1));
    let grant = Digest::hash(b"enrollment and current grants");
    let digest = binding.conversation_proof_digest(grant, &target).unwrap();
    assert_ne!(digest, grant);
    assert_ne!(
        digest,
        binding
            .conversation_proof_digest(Digest::hash(b"other grant"), &target)
            .unwrap()
    );
    assert!(
        native_binding()
            .conversation_proof_digest(grant, &target)
            .is_err()
    );
    let mut second_worker = target.clone();
    second_worker.worker_generation = worker_generation(2);
    second_worker.reported_uuid = target.reported_uuid;
    assert!(
        binding
            .conversation_proof_digest(grant, &second_worker)
            .is_err()
    );
    for field in [
        "location",
        "reported_session_id",
        "transport_accepted",
        "acknowledged",
    ] {
        let mut claimed = json!(&target);
        claimed[field] = json!("provider supplied");
        assert!(serde_json::from_value::<ConversationProofTarget>(claimed).is_err());
    }
}

#[test]
fn conversation_proof_local_ciphertext_binds_the_server_epoch_and_envelope() {
    let original = test_envelope();
    let response = proof_response(original);
    let envelope: Envelope = serde_json::from_value(response["envelope"].clone()).unwrap();
    let sealed = response["sealed_challenge"].as_str().unwrap();
    assert!(open(&mut envelope.clone(), &[87; 32], sealed).is_err());
    for (field, value) in [
        ("incarnation", json!(Uuid::new_v4())),
        ("server_id", json!(Uuid::new_v4())),
        ("challenge_id", json!(Uuid::new_v4())),
        (
            "payload_sha256",
            json!(Digest::hash(b"wrong recipient/attempt")),
        ),
        ("issuer_generation", json!("2")),
        ("expires_at", json!("2026-12-04T03:00:01Z")),
    ] {
        let mut changed = response["envelope"].clone();
        changed[field] = value;
        let mut altered: Envelope = serde_json::from_value(changed).unwrap();
        assert!(open(&mut altered, &TEST_KEY, sealed).is_err(), "{field}");
    }
}

async fn desktop_machine(f: &Fixture) -> (Key, Credentials, BrokerBinding) {
    desktop_machine_with_binding(f, claude_binding()).await
}

async fn desktop_machine_with_binding(
    f: &Fixture,
    mut binding: BrokerBinding,
) -> (Key, Credentials, BrokerBinding) {
    let key = Key::new();
    binding
        .capabilities
        .extend(["session_inbox".into(), "history_list".into()]);
    let mut grant = machine_approval(Permission::Read);
    binding.root_fingerprint = Digest::canonical(&(
        "checklist-cli-workspace-v1",
        &binding.root_ref,
        APP_WORKSPACE.0.to_string(),
        APP_WORKSPACE.1.to_string(),
    ))
    .unwrap();
    grant.workspaces[0].root_fingerprint = binding.root_fingerprint;
    grant.providers = [binding.provider.clone()].into();
    grant.workspaces[0]
        .binding_scope
        .clone_from(&binding.binding_scope);
    grant.workspaces[0]
        .capabilities
        .extend(["session_inbox".into(), "history_list".into()]);
    let machine = f.enroll_approved_machine(MACHINE_ID, &key, grant).await;
    (key, machine, binding)
}

fn app_target() -> ConversationProofTarget {
    let mut target = target(worker_generation(1)).with_signed_location([31; 20], APP_WORKSPACE);
    target.reported_uuid = Some(Uuid::new_v4());
    target
}

async fn issue(
    f: &Fixture,
    machine: &Credentials,
    binding: &BrokerBinding,
    target: &ConversationProofTarget,
) -> Envelope {
    let value = f
        .service
        .conversation_proof_challenge(
            &machine.access_token,
            binding,
            target,
            &encode_secret(&TEST_KEY),
        )
        .await
        .unwrap();
    let proof = pending(value);
    let reason = as_reply(proof.sealed_challenge());
    let (_, mut envelope) = proof
        .accept_reply(&mut reason.as_bytes(), async || Ok(()))
        .await
        .unwrap();
    envelope.command_id = Uuid::new_v4();
    envelope
}

fn signed_enrollment(key: &Key, binding: &BrokerBinding, envelope: &Envelope) -> AgentEnroll {
    AgentEnroll {
        challenge_id: envelope.challenge_id,
        command_id: envelope.command_id,
        binding: binding.clone(),
        signature: key.sign(envelope),
    }
}

#[tokio::test]
async fn conversation_proof_l2_exact_recipient_and_expiry_replay_race() {
    let f = Fixture::new().await;
    let (key, machine, binding) = desktop_machine(&f).await;
    let target = app_target();
    let envelope = issue(&f, &machine, &binding, &target).await;
    let finish = || {
        f.service.enroll_agent_with_proof(
            &machine.access_token,
            signed_enrollment(&key, &binding, &envelope),
            Some(&target),
        )
    };
    let (a, b) = tokio::join!(finish(), finish());
    match (a, b) {
        (Ok(agent), Err(error)) | (Err(error), Ok(agent)) => {
            assert_eq!(agent.audience, Audience::Agent);
            error_code::<()>(Err(error), "FORBIDDEN");
        }
        _ => panic!("exactly one transaction may enroll"),
    }
    error_code(finish().await, "FORBIDDEN");
    let expired = issue(&f, &machine, &binding, &target).await;
    sqlx::query("UPDATE checklist.auth_challenges SET expires_at=clock_timestamp() WHERE id=$1")
        .bind(expired.challenge_id)
        .execute(&f.pool)
        .await
        .unwrap();
    error_code(
        f.service
            .enroll_agent_with_proof(
                &machine.access_token,
                signed_enrollment(&key, &binding, &expired),
                Some(&target),
            )
            .await,
        "FORBIDDEN",
    );
}

#[tokio::test]
async fn conversation_proof_l2_proof_backed_session_requires_fresh_native_proof() {
    let f = Fixture::new().await;
    let (key, machine, binding) = desktop_machine(&f).await;
    let target = app_target();
    let envelope = issue(&f, &machine, &binding, &target).await;
    let initial = f
        .service
        .enroll_agent_with_proof(
            &machine.access_token,
            signed_enrollment(&key, &binding, &envelope),
            Some(&target),
        )
        .await
        .unwrap();

    let mut plain = f
        .service
        .agent_challenge(&machine.access_token, &binding)
        .await
        .unwrap()
        .envelope;
    plain.command_id = Uuid::new_v4();
    error_code(
        f.service
            .enroll_agent(
                &machine.access_token,
                signed_enrollment(&key, &binding, &plain),
            )
            .await,
        "FORBIDDEN",
    );

    let mut legacy = target.clone();
    legacy.signed_location = None;
    legacy.delivery_attempt = Uuid::new_v4();
    let legacy_envelope = issue(&f, &machine, &binding, &legacy).await;
    error_code(
        f.service
            .enroll_agent_with_proof(
                &machine.access_token,
                signed_enrollment(&key, &binding, &legacy_envelope),
                Some(&legacy),
            )
            .await,
        "FORBIDDEN",
    );

    let mut next_target = target;
    next_target.delivery_attempt = Uuid::new_v4();
    let fresh = issue(&f, &machine, &binding, &next_target).await;
    let next = f
        .service
        .enroll_agent_with_proof(
            &machine.access_token,
            signed_enrollment(&key, &binding, &fresh),
            Some(&next_target),
        )
        .await
        .unwrap();
    assert_eq!(next.issuer_id, initial.issuer_id);
    assert_app_location(&f, &next.issuer_id, &binding, &next_target, &fresh.origin).await;
}

async fn assert_app_location(
    f: &Fixture,
    session: &str,
    binding: &BrokerBinding,
    target: &ConversationProofTarget,
    origin: &str,
) {
    let item = collision::roster_item(f, session).await;
    assert_eq!(item["proof_level"], "app_level");
    assert!(
        item["label"]
            .as_str()
            .unwrap()
            .ends_with(" · App-level proof")
    );
    assert_eq!(
        item["reported_location"],
        json!({"conversation_uuid":target.reported_uuid})
    );
    assert_eq!(
        item["proven_location"],
        json!({
            "proof_level":"app_level",
            "binding":"exclusive_stdio",
            "method":"native_delivery",
            "server_origin":origin,
            "machine_id":MACHINE_ID,
            "provider":"claude",
            "workspace_id":binding.workspace_id,
            "root_ref":binding.root_ref,
            "native_installation":binding.native_installation,
            "worker_generation":binding.conversation,
            "app_cdhash":"1f".repeat(20),
            "workspace_device":APP_WORKSPACE.0.to_string(),
            "workspace_inode":APP_WORKSPACE.1.to_string(),
        })
    );
    let sessions = f
        .service
        .session_list(
            &f.owner.access_token,
            fixtures::PROJECT,
            &json!({}),
            &checklist_store_activity_service::activity::CursorKey::new(1, [1; 32]),
        )
        .await
        .unwrap();
    assert!(
        sessions["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| { item["id"] == session && item["proof_level"] == "app_level" })
    );
}

#[tokio::test]
async fn conversation_proof_l2_wrong_peer_thread_route_and_changed_grant() {
    let f = Fixture::new().await;
    let (key, machine, binding) = desktop_machine(&f).await;
    let target = app_target();
    let envelope = issue(&f, &machine, &binding, &target).await;
    let sign = || signed_enrollment(&key, &binding, &envelope);
    let changed_build = target.clone().with_signed_location([32; 20], APP_WORKSPACE);
    let mut variants = [
        target.clone(),
        target.clone(),
        target.clone(),
        target.clone(),
        changed_build,
    ];
    variants[0].channel_pin = Digest::hash(b"sibling channel");
    variants[1].native_target = Digest::hash(b"sibling native target");
    variants[2].delivery_attempt = Uuid::new_v4();
    variants[3].worker_generation = worker_generation(2);
    let errors = [
        "FORBIDDEN",
        "FORBIDDEN",
        "FORBIDDEN",
        "INVALID_INPUT",
        "FORBIDDEN",
    ];
    for (wrong, expected) in variants.into_iter().zip(errors) {
        error_code(
            f.service
                .enroll_agent_with_proof(&machine.access_token, sign(), Some(&wrong))
                .await,
            expected,
        );
    }
    error_code(
        f.service.enroll_agent(&machine.access_token, sign()).await,
        "FORBIDDEN",
    );
    sqlx::query("UPDATE checklist.workspace_grants SET revision=revision+1 WHERE id=$1")
        .bind(&binding.workspace_id)
        .execute(&f.pool)
        .await
        .unwrap();
    error_code(
        f.service
            .enroll_agent_with_proof(&machine.access_token, sign(), Some(&target))
            .await,
        "FORBIDDEN",
    );
    let used: bool =
        sqlx::query_scalar("SELECT used_at IS NOT NULL FROM checklist.auth_challenges WHERE id=$1")
            .bind(envelope.challenge_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert!(!used);
}

#[tokio::test]
async fn conversation_proof_l2_http_wire_returns_only_sealed_nonce() {
    let f = Fixture::new().await;
    let (key, machine, binding) = desktop_machine(&f).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let router = checklist_api_identity::identity::router(f.service.clone(), proof_projection, |name| {
        matches!(
            name,
            "settings_read"
                | "settings_write"
                | "session_inbox"
                | "history_list"
                | "human_request_answer"
        )
    });
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    let target = app_target();
    let challenge = client.post(format!("{origin}/v1/auth/agents/challenge"))
        .bearer_auth(&machine.access_token)
        .header("content-type", "application/json")
        .body(json!({"binding":binding,"conversation_proof":target,"opening_key":encode_secret(&TEST_KEY)}).to_string())
        .send().await.unwrap();
    assert_eq!(challenge.status(), 200);
    assert_eq!(challenge.headers()["cache-control"], "no-store");
    let value: Value = serde_json::from_slice(&challenge.bytes().await.unwrap()).unwrap();
    assert_eq!(value.as_object().unwrap().len(), 2);
    assert_eq!(value["envelope"]["challenge_nonce"], "");
    let proof = pending(value);
    let call = as_reply(proof.sealed_challenge());
    let (_, mut envelope) = proof
        .accept_reply(&mut call.as_bytes(), async || Ok(()))
        .await
        .unwrap();
    envelope.command_id = Uuid::new_v4();
    let enrolled = client.post(format!("{origin}/v1/auth/agents/enroll"))
        .bearer_auth(&machine.access_token)
        .header("content-type", "application/json")
        .body(json!({"conversation_proof":target,"enrollment":{
            "challenge_id":envelope.challenge_id,"command_id":envelope.command_id,"binding":binding,
            "signature":key.wire_signature(&envelope)
        }}).to_string()).send().await.unwrap();
    assert_eq!(enrolled.status(), 200);
    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());
}

fn proof_projection(_: &Extensions, value: &Value) -> Response {
    Json(value).into_response()
}
