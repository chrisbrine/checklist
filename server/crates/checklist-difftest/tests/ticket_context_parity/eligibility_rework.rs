//! End-to-end PostgreSQL 19 verification for CL-632 Wave 1 rework finding F2
//! (`policy_acknowledge` checkpoint, revision, manifest, and primary-workspace
//! guards) plus shared workspace worker enrollment helper.

use super::eligibility_harness::{EligibilityHarness, assert_role_action, find_action, has_action};
use super::*;
use checklist_domain::identity::{Digest, FULL_AGENT_CAPABILITY, KeyPurpose, Permission};
use checklist_store_identity::Credentials;
use identity_fixture::{Key, machine_approval, native_binding};
use uuid::Uuid;

#[tokio::test]
async fn policy_acknowledge_enforces_checkpoint_revision_manifest_and_workspace_guards() {
    let h = EligibilityHarness::new().await;
    let (task, claim) = claim_new_ticket(&h, &h.worker_a, "Pending policy").await;
    let attempt_id = claim["id"].as_str().unwrap().to_owned();
    let token = claim["claim_token"].as_str().unwrap().to_owned();
    let pending_rev = apply_checkpoint_active_policy(&h).await;

    verify_policy_before_and_after_checkpoint(&h, &task, &attempt_id, &token, pending_rev).await;
    verify_policy_revision_guards(&h, &task, &attempt_id, &token, pending_rev).await;
    verify_policy_manifest_guard(&h, &task, &attempt_id, &token, pending_rev).await;
    verify_policy_ack_success(&h, &task, &token).await;
    verify_policy_primary_workspace_guard(&h).await;
}

pub(super) async fn claim_new_ticket(
    h: &EligibilityHarness,
    caller: &Credentials,
    brief: &str,
) -> (String, Value) {
    let task = h.create_ticket("queued", "ready", brief).await;
    let claim = h
        .ok(
            caller,
            "work_claim",
            &json!({"project_id":PROJECT,"task_id":task,"expected_revision":1}),
        )
        .await;
    (task, claim)
}

pub(super) async fn apply_checkpoint_active_policy(h: &EligibilityHarness) -> i64 {
    let rev: i64 =
        sqlx::query_scalar("SELECT revision::bigint FROM checklist.projects WHERE id=$1")
            .bind(PROJECT)
            .fetch_one(&h.fixture.pool)
            .await
            .unwrap();
    let applied = h
        .ok(
            &h.worker_b,
            "policy_apply",
            &json!({
                "project_id": PROJECT,
                "expected_revision": rev,
                "mode": "checkpoint_active",
                "reason": "Require fresh checkpoint before continuing",
                "policy": {
                    "allowed_providers": ["codex", "claude"],
                    "allow_human_decision_evidence": true,
                    "required_gates": ["review"],
                    "release_set_holds": false,
                },
            }),
        )
        .await;
    applied["policy_revision"].as_i64().unwrap()
}

async fn verify_policy_before_and_after_checkpoint(
    h: &EligibilityHarness,
    task: &str,
    attempt_id: &str,
    token: &str,
    pending_rev: i64,
) {
    let before = h.context(&h.worker_a, task, "summary").await;
    assert_role_action(&before, "holder", "checkpoint_work");
    assert!(!has_action(&before, "acknowledge_policy") && !has_action(&before, "submit_work"));
    assert_eq!(
        h.error_code(
            &h.worker_a,
            "policy_acknowledge",
            &json!({
                "project_id": PROJECT, "attempt_id": attempt_id, "claim_token": token,
                "policy_revision": pending_rev, "reason": "Too early",
            }),
        )
        .await,
        "CHECKPOINT_REQUIRED"
    );

    let mut cp = find_action(&before, "checkpoint_work")["arguments"].clone();
    cp["claim_token"] = json!(token);
    cp["progress"] = json!("Checkpointed after policy change");
    h.ok(&h.worker_a, "work_checkpoint", &cp).await;

    let after = h.context(&h.worker_a, task, "summary").await;
    assert_role_action(&after, "holder", "acknowledge_policy");
    assert!(
        find_action(&after, "acknowledge_policy")["arguments"]
            .get("policy_revision")
            .is_none()
    );
}

async fn verify_policy_revision_guards(
    h: &EligibilityHarness,
    task: &str,
    attempt_id: &str,
    token: &str,
    pending_rev: i64,
) {
    sqlx::query("UPDATE checklist.projects SET policy_revision=$2 WHERE id=$1")
        .bind(PROJECT)
        .bind(pending_rev + 5)
        .execute(&h.fixture.pool)
        .await
        .unwrap();
    let bumped = h.context(&h.worker_a, task, "summary").await;
    assert!(
        find_action(&bumped, "acknowledge_policy")["arguments"]
            .get("policy_revision")
            .is_none()
    );
    assert_eq!(
        h.error_code(
            &h.worker_a,
            "policy_acknowledge",
            &json!({
                "project_id": PROJECT, "attempt_id": attempt_id, "claim_token": token,
                "policy_revision": pending_rev + 5, "reason": "Wrong project rev",
            }),
        )
        .await,
        "POLICY_CHANGED"
    );

    set_ticket_pending_policy_rev(h, task, pending_rev + 1).await;
    let diverged = h.context(&h.worker_a, task, "summary").await;
    assert_role_action(&diverged, "holder", "await_policy_acknowledgment");
    assert!(!has_action(&diverged, "acknowledge_policy"));
    assert_eq!(
        h.error_code(
            &h.worker_a,
            "policy_acknowledge",
            &json!({
                "project_id": PROJECT, "attempt_id": attempt_id, "claim_token": token,
                "policy_revision": pending_rev, "reason": "Diverged ticket rev",
            }),
        )
        .await,
        "POLICY_CHANGED"
    );
    set_ticket_pending_policy_rev(h, task, pending_rev).await;
}

async fn set_ticket_pending_policy_rev(h: &EligibilityHarness, task: &str, rev: i64) {
    sqlx::query(
        "UPDATE checklist.tickets
         SET revision=revision+1,
             details=jsonb_set(details, '{pending_policy_revision}', to_jsonb($3::bigint))
         WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(task)
    .bind(rev)
    .execute(&h.fixture.pool)
    .await
    .unwrap();
}

async fn verify_policy_manifest_guard(
    h: &EligibilityHarness,
    task: &str,
    attempt_id: &str,
    token: &str,
    pending_rev: i64,
) {
    let manifest_id = Uuid::new_v4().to_string();
    let digest = Digest::hash(b"mismatched-manifest");
    sqlx::query(
        "INSERT INTO checklist.manifests
           (project_id,id,revision,task_id,digest,acceptance_revision,created_at,details)
         VALUES($1,$2,1,$3,$4,1,clock_timestamp(),'{\"policy_snapshot\":{\"other\":true}}')",
    )
    .bind(PROJECT)
    .bind(&manifest_id)
    .bind(task)
    .bind(digest.as_bytes())
    .execute(&h.fixture.pool)
    .await
    .unwrap();
    set_ticket_manifest(h, task, Some(&manifest_id)).await;
    let denied = h.context(&h.worker_a, task, "summary").await;
    assert_role_action(&denied, "holder", "await_policy_acknowledgment");
    assert!(!has_action(&denied, "acknowledge_policy"));
    assert_eq!(
        h.error_code(
            &h.worker_a,
            "policy_acknowledge",
            &json!({
                "project_id": PROJECT, "attempt_id": attempt_id, "claim_token": token,
                "policy_revision": pending_rev, "reason": "Manifest mismatch",
            }),
        )
        .await,
        "POLICY_DENIED"
    );
    set_ticket_manifest(h, task, None).await;
}

async fn set_ticket_manifest(h: &EligibilityHarness, task: &str, manifest_id: Option<&str>) {
    sqlx::query(
        "UPDATE checklist.tickets SET current_manifest_id=$3, revision=revision+1
         WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(task)
    .bind(manifest_id)
    .execute(&h.fixture.pool)
    .await
    .unwrap();
}

async fn verify_policy_ack_success(h: &EligibilityHarness, task: &str, token: &str) {
    let restored = h.context(&h.worker_a, task, "summary").await;
    assert_role_action(&restored, "holder", "acknowledge_policy");
    let mut ack = find_action(&restored, "acknowledge_policy")["arguments"].clone();
    ack["claim_token"] = json!(token);
    ack["reason"] = json!("Reviewed updated policy after checkpoint");
    mcp_tool_ok(h, &h.worker_a, "policy_acknowledge", &ack).await;
    let done = h.context(&h.worker_a, task, "summary").await;
    assert_role_action(&done, "holder", "continue_implementation");
    assert!(has_action(&done, "submit_work"));
}

async fn mcp_tool_ok(h: &EligibilityHarness, caller: &Credentials, tool: &str, args: &Value) {
    let url = h.url.join("v1/command-admissions").unwrap();
    let req = h.client.post(url).bearer_auth(&caller.access_token);
    let admit = req.send().await.unwrap();
    let minted: Value = serde_json::from_str(&admit.text().await.unwrap()).unwrap();
    let mut arguments = args.clone();
    arguments["command_id"] = minted["command_id"].clone();
    let proto = "2026-07-28";
    let body = json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": tool, "arguments": arguments, "_meta": {
            "checklist/command-admission": minted["command_admission"],
            "io.modelcontextprotocol/protocolVersion": proto,
            "io.modelcontextprotocol/clientInfo": {"name": "cl632-test", "version": "1"},
            "io.modelcontextprotocol/clientCapabilities": {},
        }},
    });
    let mcp = h.client.post(h.url.join("mcp").unwrap());
    let resp = mcp
        .bearer_auth(&caller.access_token)
        .header("Mcp-Protocol-Version", proto)
        .header("Mcp-Method", "tools/call")
        .header("Mcp-Name", tool)
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .body(body.to_string())
        .send()
        .await
        .unwrap();
    let (status, text) = (resp.status(), resp.text().await.unwrap());
    assert_eq!(status, StatusCode::OK, "mcp {tool}: {text}");
    let reply: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(reply["result"]["isError"], false, "mcp {tool}: {reply}");
}

async fn verify_policy_primary_workspace_guard(h: &EligibilityHarness) {
    let machine_id = "elig-cont-machine";
    let secondary_worker = enroll_workspace_worker(
        h,
        machine_id,
        "elig-cont-primary-ws",
        OTHER_PROJECT,
        "codex_container",
        true,
    )
    .await;
    bind_secondary_workspace(h, machine_id, &secondary_worker.issuer_id).await;
    let (task, claim) = claim_new_ticket(h, &secondary_worker, "Secondary ws policy").await;
    let attempt_id = claim["id"].as_str().unwrap();
    let token = claim["claim_token"].as_str().unwrap();
    let pending_rev = apply_checkpoint_active_policy(h).await;

    let before = h.context(&secondary_worker, &task, "summary").await;
    assert_role_action(&before, "holder", "await_policy_acknowledgment");
    let mut cp = find_action(&before, "checkpoint_work")["arguments"].clone();
    cp["claim_token"] = json!(token);
    cp["progress"] = json!("Checkpoint on secondary project workspace");
    h.ok(&secondary_worker, "work_checkpoint", &cp).await;

    let after = h.context(&secondary_worker, &task, "summary").await;
    assert_role_action(&after, "holder", "await_policy_acknowledgment");
    assert!(has_action(&after, "checkpoint_work") && !has_action(&after, "acknowledge_policy"));
    assert_eq!(
        h.error_code(
            &secondary_worker,
            "policy_acknowledge",
            &json!({
                "project_id": PROJECT, "attempt_id": attempt_id, "claim_token": token,
                "policy_revision": pending_rev, "reason": "Non-primary workspace",
            }),
        )
        .await,
        "STALE_CLAIM"
    );
}

pub(super) async fn enroll_workspace_worker(
    h: &EligibilityHarness,
    machine_id: &str,
    workspace_id: &str,
    project_id: &str,
    scope: &str,
    all_projects: bool,
) -> Credentials {
    let key = Key::new();
    let root_ref = format!("file:///{workspace_id}");
    let mut approval = machine_approval(Permission::Write);
    approval.all_projects = all_projects;
    approval.workspaces[0].id = workspace_id.into();
    approval.workspaces[0].project_id = project_id.into();
    approval.workspaces[0].root_ref = root_ref.clone();
    approval.workspaces[0].binding_scope = scope.into();
    approval.workspaces[0].capabilities = [FULL_AGENT_CAPABILITY.to_owned()].into();
    let machine = h
        .fixture
        .enroll_machine_target(
            &key,
            key.target(machine_id, KeyPurpose::MachineAttestation),
            approval,
        )
        .await;
    let mut binding = native_binding();
    binding.workspace_id = workspace_id.into();
    binding.root_ref = root_ref;
    binding.binding_scope = scope.into();
    binding.capabilities = [FULL_AGENT_CAPABILITY.to_owned()].into();
    binding.conversation = format!("conv-{workspace_id}");
    h.fixture.agent(&key, &machine, &binding).await
}

async fn bind_secondary_workspace(h: &EligibilityHarness, machine_id: &str, session_id: &str) {
    let alt_ws = "elig-cont-project-ws";
    let fp = Digest::hash(b"elig-cont-project-ws");
    sqlx::query(
        "INSERT INTO checklist.workspace_grants
           (id,project_id,machine_id,revision,root_ref,root_fingerprint,binding_scope,permission)
         VALUES($1,$2,$3,1,'file:///elig-cont-project',$4,'codex_container','write')",
    )
    .bind(alt_ws)
    .bind(PROJECT)
    .bind(machine_id)
    .bind(fp.as_bytes())
    .execute(&h.fixture.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.identity_workspace_capabilities(workspace_id,capabilities)
         VALUES($1,'[\"full\"]')",
    )
    .bind(alt_ws)
    .execute(&h.fixture.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.project_grants(project_id,issuer_id,generation,workspace_id,capabilities)
         VALUES($1,$2,1,$3,'[\"full\"]')
         ON CONFLICT(project_id,issuer_id) DO UPDATE SET workspace_id=$3",
    )
    .bind(PROJECT)
    .bind(session_id)
    .bind(alt_ws)
    .execute(&h.fixture.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.session_projects
           (project_id,session_id,generation,workspace_id,status,inbox_ordinal)
         VALUES($1,$2,1,$3,'active',1)
         ON CONFLICT(project_id,session_id) DO UPDATE SET workspace_id=$3",
    )
    .bind(PROJECT)
    .bind(session_id)
    .bind(alt_ws)
    .execute(&h.fixture.pool)
    .await
    .unwrap();
}
