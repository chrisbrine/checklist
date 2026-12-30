//! CL-779: a re-enrolled Triage orchestrator is told to resume, not refused like a stranger.
//! Covers task_create with a Triage target and group_membership for the current orchestrator,
//! re-enrolled Codex and Claude (T3 container) sessions, another session and the owner route.

use super::harness::{ALL_CAPS, EPIC_A, Pass31Env, TRIAGE_A};
use crate::identity_fixture::{
    Key, PROJECT, Signed, approve_bound_workspace, native_binding, sign_command,
};
use axum::http::header;
use checklist_client::commands::mcp::Mcp;
use checklist_domain::identity::{BrokerBinding, Digest, KeyPurpose, Permission, encode_secret};
use checklist_store_identity::Credentials;
use serde_json::{Value, json};

const RECOVERY: &str = "TRIAGE_ORCHESTRATION_RECOVERY_REQUIRED";

#[checklist_test_pg::pg_test]
async fn cl_779_reenrolled_codex_orchestrator_resumes_then_edits_its_triage() {
    let env = Pass31Env::new().await;
    let mut lead = env.mcp(&env.worker_a);
    let mut stranger = env.mcp(&env.worker_b);
    let started = env.ok(&mut lead, "triage_orchestrate", start_args()).await;
    assert_eq!(
        started["data"]["orchestration"]["state"], "active",
        "{started}"
    );
    assert_current_orchestrator_edits(&env, &mut lead).await;
    assert_stranger_refused(&env, &mut stranger).await;

    let reenrolled = env.reenroll_worker_a().await;
    assert_eq!(reenrolled.issuer_id, env.worker_a.issuer_id);
    let mut lead = env.mcp(&reenrolled);
    let resume = assert_recovery_refusals(&env, &mut lead).await;
    assert_stranger_refused(&env, &mut stranger).await;
    let resumed = env.ok(&mut lead, "triage_orchestrate", resume).await;
    assert_eq!(
        resumed["data"]["orchestration_connection"], "current",
        "{resumed}"
    );
    assert_current_orchestrator_edits(&env, &mut lead).await;
    assert_owner_route(&env).await;
}

#[checklist_test_pg::pg_test]
async fn cl_779_reenrolled_claude_container_orchestrator_resumes_and_a_new_session_takes_over() {
    let env = Pass31Env::new().await;
    let (key, machine, binding, first, _) = start_claude_triage(&env).await;

    let reenrolled = env.fixture.agent(&key, &machine, &binding).await;
    assert_eq!(reenrolled.issuer_id, first.issuer_id);
    assert_ne!(reenrolled.issuer_generation, first.issuer_generation);
    let mut lead = env.mcp(&reenrolled);
    let resume = assert_recovery_refusals(&env, &mut lead).await;
    env.ok(&mut lead, "triage_orchestrate", resume).await;
    assert_current_orchestrator_edits(&env, &mut lead).await;

    // A new provider process of the same T3 thread gets a new Checklist session ID.
    let next_process = BrokerBinding {
        conversation: "t3-thread-new-process".into(),
        ..binding
    };
    let successor = env.fixture.agent(&key, &machine, &next_process).await;
    assert_ne!(successor.issuer_id, first.issuer_id);
    let mut successor = env.mcp(&successor);
    assert_stranger_refused(&env, &mut successor).await;
    let mut takeover = assert_resume_names_takeover(&env, &mut successor).await;
    takeover["reason"] = json!("Same T3 thread, new provider process and Checklist session");
    let taken = env.ok(&mut successor, "triage_orchestrate", takeover).await;
    assert_eq!(
        taken["data"]["orchestration_connection"], "current",
        "{taken}"
    );
    assert_current_orchestrator_edits(&env, &mut successor).await;
}

fn start_args() -> Value {
    json!({"project_id": PROJECT, "triage_id": TRIAGE_A, "action": "start", "expected_revision": 1})
}

pub(super) async fn start_claude_triage(
    env: &Pass31Env,
) -> (Key, Credentials, BrokerBinding, Credentials, Mcp) {
    let (key, machine, binding) = claude_machine(env).await;
    let first = env.fixture.agent(&key, &machine, &binding).await;
    let mut lead = env.mcp(&first);
    env.ok(&mut lead, "triage_orchestrate", start_args()).await;
    (key, machine, binding, first, lead)
}

/// A Claude T3 container machine with its own approved workspace.
async fn claude_machine(env: &Pass31Env) -> (Key, Credentials, BrokerBinding) {
    let capabilities = ALL_CAPS.iter().map(|s| (*s).to_owned());
    let binding = BrokerBinding {
        provider: "claude".into(),
        native_installation: "t3code-claude".into(),
        binding_scope: "claude_container".into(),
        conversation: "t3-thread-1".into(),
        ..container_binding("claude", capabilities)
    };
    enroll_container_machine(env, binding).await
}

/// A worker and orchestrator binding with its own workspace (workspace IDs are global).
pub(super) fn container_binding(
    label: &str,
    capabilities: impl IntoIterator<Item = String>,
) -> BrokerBinding {
    BrokerBinding {
        workspace_id: format!("cl779-{label}-workspace"),
        root_ref: format!("cl779-{label}-root"),
        root_fingerprint: Digest::hash(format!("cl779 {label} root").as_bytes()),
        roles: ["worker", "reviewer", "orchestrator"]
            .map(str::to_owned)
            .into(),
        capabilities: capabilities.into_iter().collect(),
        ..native_binding()
    }
}

/// Approve and enroll a machine for exactly this binding's workspace.
pub(super) async fn enroll_container_machine(
    env: &Pass31Env,
    binding: BrokerBinding,
) -> (Key, Credentials, BrokerBinding) {
    let mut approval = approve_bound_workspace(&binding, Permission::Write);
    approval.all_projects = true;
    let key = Key::new();
    let machine_id = format!("{}-machine", binding.workspace_id);
    let target = key.target(&machine_id, KeyPurpose::MachineAttestation);
    let machine = env
        .fixture
        .enroll_machine_target(&key, target, approval)
        .await;
    (key, machine, binding)
}

pub(super) async fn triage_revision(env: &Pass31Env) -> i64 {
    sqlx::query_scalar(
        "SELECT revision::bigint FROM checklist.triages WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(TRIAGE_A)
    .fetch_one(&env.fixture.pool)
    .await
    .unwrap()
}

pub(super) async fn new_ticket(env: &Pass31Env, mcp: &mut Mcp, title: &str, triage: bool) -> Value {
    let mut args = json!({"project_id": PROJECT, "title": title, "brief": "CL-779 fixture",
        "readiness": "ready", "epic_id": EPIC_A});
    if triage {
        args["triage_id"] = json!(TRIAGE_A);
    }
    env.call(mcp, "task_create", args).await
}

pub(super) fn add_args(task: &str, revision: i64, action: &str) -> Value {
    json!({"project_id": PROJECT, "group_id": TRIAGE_A, "task_id": task,
        "expected_revision": revision, "action": action})
}

async fn assert_current_orchestrator_edits(env: &Pass31Env, mcp: &mut Mcp) {
    let created = new_ticket(env, mcp, "Orchestrator capture", true).await;
    assert_ne!(created["isError"], true, "{created}");
    let created = &created["structuredContent"]["data"];
    assert_eq!(created["triage_membership"]["state"], "member", "{created}");
    let loose = new_ticket(env, mcp, "Loose ticket", false).await;
    let task = loose["structuredContent"]["data"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let added = env
        .ok(
            mcp,
            "group_membership",
            add_args(&task, triage_revision(env).await, "add"),
        )
        .await;
    assert!(
        added["data"]["task_ids"]
            .as_array()
            .unwrap()
            .contains(&json!(task)),
        "{added}"
    );
    let removed = env
        .ok(
            mcp,
            "group_membership",
            add_args(&task, triage_revision(env).await, "remove"),
        )
        .await;
    assert!(
        !removed["data"]["task_ids"]
            .as_array()
            .unwrap()
            .contains(&json!(task)),
        "{removed}"
    );
}

async fn assert_stranger_refused(env: &Pass31Env, mcp: &mut Mcp) {
    let created = new_ticket(env, mcp, "Stranger capture", true).await;
    assert_eq!(
        created["structuredContent"]["error"]["code"], "TRIAGE_ORCHESTRATED",
        "{created}"
    );
    let loose = new_ticket(env, mcp, "Stranger ticket", false).await;
    let task = loose["structuredContent"]["data"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let refused = env
        .err(
            mcp,
            "group_membership",
            add_args(&task, triage_revision(env).await, "add"),
        )
        .await;
    assert_orchestrated_refusal(&refused);
}

pub(super) fn assert_orchestrated_refusal(refused: &Value) {
    assert_eq!(refused["error"]["code"], "TRIAGE_ORCHESTRATED", "{refused}");
    let step = refused["error"]["details"]["recovery_step"]
        .as_str()
        .unwrap();
    assert!(
        step.contains("action=takeover") && step.contains("message_send"),
        "{refused}"
    );
    assert_ne!(
        refused["recovery"]["next_action"]["tool"], "triage_orchestrate",
        "{refused}"
    );
}

/// Both routes refuse with the recovery code and a ready resume; returns the resume arguments.
async fn assert_recovery_refusals(env: &Pass31Env, mcp: &mut Mcp) -> Value {
    let revision = triage_revision(env).await;
    let tickets_before = ticket_count(env).await;
    let created = new_ticket(env, mcp, "Re-enrolled capture", true).await;
    let created = &created["structuredContent"];
    assert_eq!(
        ticket_count(env).await,
        tickets_before,
        "task_create rolls back"
    );
    let loose = new_ticket(env, mcp, "Re-enrolled ticket", false).await;
    let task = loose["structuredContent"]["data"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let refused = env
        .err(mcp, "group_membership", add_args(&task, revision, "add"))
        .await;
    let expected = json!({"project_id": PROJECT, "triage_id": TRIAGE_A, "expected_revision": revision,
        "action": "resume", "reason": "Resume the same verified native conversation"});
    assert_resume_action(created, &expected);
    assert_resume_action(&refused, &expected);
    assert_eq!(
        triage_revision(env).await,
        revision,
        "refusals change nothing"
    );
    expected
}

/// The refusal's MCP next action and its own resume_command are the same ready resume.
pub(super) fn assert_resume_action(reply: &Value, expected: &Value) {
    assert_eq!(reply["error"]["code"], RECOVERY, "{reply}");
    let next = &reply["recovery"]["next_action"];
    assert_eq!(next["tool"], "triage_orchestrate", "{reply}");
    assert_eq!(next["arguments"], *expected, "{reply}");
    let command = &reply["error"]["details"]["resume_command"]["arguments"];
    assert_eq!(*command, *expected, "{reply}");
}

async fn assert_resume_names_takeover(env: &Pass31Env, mcp: &mut Mcp) -> Value {
    let revision = triage_revision(env).await;
    let resume = json!({"project_id": PROJECT, "triage_id": TRIAGE_A, "expected_revision": revision,
        "action": "resume", "reason": "Same conversation"});
    let refused = env.err(mcp, "triage_orchestrate", resume).await;
    assert_eq!(refused["error"]["code"], "TRIAGE_ORCHESTRATED", "{refused}");
    assert!(
        refused["error"]["details"]["reason"]
            .as_str()
            .unwrap()
            .contains("takeover")
    );
    let next = &refused["recovery"]["next_action"];
    assert_eq!(next["tool"], "triage_orchestrate", "{refused}");
    // Takeover needs the caller's own reason, so the ready arguments omit it.
    let expected = json!({"project_id": PROJECT, "triage_id": TRIAGE_A,
        "expected_revision": revision, "action": "takeover"});
    assert_eq!(next["arguments"], expected, "{refused}");
    next["arguments"].clone()
}

async fn ticket_count(env: &Pass31Env) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM checklist.tickets WHERE project_id=$1")
        .bind(PROJECT)
        .fetch_one(&env.fixture.pool)
        .await
        .unwrap()
}

/// The owner proof route stays unchanged while an agent orchestrates the Triage.
async fn assert_owner_route(env: &Pass31Env) {
    let created = owner_command(
        env,
        "task_create",
        json!({"title": "Owner capture",
        "brief": "CL-779 owner", "readiness": "ready", "epic_id": EPIC_A, "triage_id": TRIAGE_A}),
    )
    .await;
    assert_eq!(
        created["data"]["triage_membership"]["state"], "member",
        "{created}"
    );
    let loose = owner_command(
        env,
        "task_create",
        json!({"title": "Owner ticket",
        "brief": "CL-779 owner", "readiness": "ready", "epic_id": EPIC_A}),
    )
    .await;
    let task = loose["data"]["id"].as_str().unwrap().to_owned();
    let mut args = add_args(&task, triage_revision(env).await, "add");
    args.as_object_mut().unwrap().remove("project_id");
    let added = owner_command(env, "group_membership", args).await;
    assert!(
        added["data"]["task_ids"]
            .as_array()
            .unwrap()
            .contains(&json!(task)),
        "{added}"
    );
}

pub(super) async fn owner_command(env: &Pass31Env, method: &str, args: Value) -> Value {
    let signed = sign_command(&env.fixture, method, Some(PROJECT), &args).await;
    let mut wire = args;
    wire["project_id"] = json!(PROJECT);
    let mut request = env
        .http
        .post(format!("{}/v1/commands/{method}", env.origin))
        .bearer_auth(&env.fixture.owner.access_token)
        .body(serde_json::to_vec(&wire).unwrap());
    for (name, value) in owner_proof_headers(&signed) {
        request = request.header(name, value);
    }
    let text = request.send().await.unwrap().text().await.unwrap();
    let body: Value = serde_json::from_str(&text).unwrap();
    assert!(
        body.get("error").is_none(),
        "{method} owner route failed: {body}"
    );
    body
}

/// The owner proof route's request headers for one signed command.
fn owner_proof_headers(signed: &Signed) -> [(&'static str, String); 6] {
    let mutation = signed.mutation();
    let proof = &signed.headers;
    [
        ("checklist-command-id", mutation.command_id.to_owned()),
        (
            "checklist-command-admission",
            mutation.admission.unwrap().to_owned(),
        ),
        ("checklist-device-id", proof.device_id.clone()),
        ("checklist-challenge-id", proof.challenge_id.to_string()),
        (
            "checklist-signature",
            encode_secret(proof.signature.as_bytes()),
        ),
        (header::CONTENT_TYPE.as_str(), "application/json".to_owned()),
    ]
}
