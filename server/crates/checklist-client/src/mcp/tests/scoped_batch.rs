use super::*;
use checklist_domain::{
    authority::{
        FILE_SCOPE_PROOF_META, FileScope, FileScopeReport, RequestedFile, SignedFileScopes,
    },
    identity::{Signature, encode_secret},
};
use std::{io, sync::Arc, time::Duration};
use upload_retry::{PROOF, fake_server};

#[tokio::test]
async fn file_scope_batch_uses_claim_admission_and_preserves_member_order() {
    let command = Uuid::new_v4();
    let (session, requests) = fake_server(vec![
        ("200 OK", catalog("batch_claim")),
        ("200 OK", admission(command)),
        ("200 OK", success(command)),
    ])
    .await;
    let mut mcp = Mcp::new(session);
    let source: Arc<dyn channel::SourceCapture> = Arc::new(ScopeSigner);
    let mut verify = async |_| Ok(None);
    let mut binding = channel::LiveBinding::new(Some(&source), &mut verify);
    let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"batch_claim",
        "arguments":{"project_id":"primary","batch_id":"batch","expected_revision":1,"policy_revision":2}}});
    let reply = mcp
        .exchange_with_dispatch(
            request,
            Some(Instant::now() + Duration::from_secs(5)),
            async |id| {
                assert_eq!(id, Some(command));
                Ok(())
            },
            &mut binding,
        )
        .await;
    assert_eq!(
        reply["result"]["structuredContent"]["command_outcome"],
        "succeeded"
    );
    let requests = requests.await.unwrap();
    assert_eq!(requests[1].path, "/v1/command-admissions");
    assert_eq!(
        requests[1].body["batch_claim"],
        json!({"project_id":"primary","batch_id":"batch"})
    );
    let params = &requests[2].body["params"];
    assert_eq!(params["name"], "batch_claim");
    let files = &params["_meta"][FILE_SCOPE_PROOF_META]["report"]["files"];
    assert_eq!(files[0]["declared_path"], "/root/one");
    assert_eq!(files[1]["declared_path"], "/root/two");
}

fn admission(command: Uuid) -> Value {
    json!({"command_id":command,"command_admission":PROOF,
        "file_scope_binding":{"session_id":"session","session_generation":1,"workspace_id":"workspace",
            "workspace_revision":1,"root_fingerprint":Digest::hash(b"root")},
        "frozen_file_scopes":[{"path":"/root/one","access":"write"},{"path":"/root/two","access":"read"}]})
}

struct ScopeSigner;

impl channel::SourceCapture for ScopeSigner {
    fn prove_file_scopes(
        &self,
        command: channel::FileScopeCommand<'_>,
        files: &[RequestedFile],
    ) -> io::Result<SignedFileScopes> {
        assert!(command.uses_frozen_scopes());
        let storage = "fleet-ext4-0000000000000001".to_owned();
        Ok(SignedFileScopes {
            report: FileScopeReport {
                binding: command.binding.clone(),
                root: "/root".into(),
                files: files
                    .iter()
                    .map(|file| FileScope {
                        storage_id: storage.clone(),
                        canonical_path: file.path.clone(),
                        declared_path: file.path.clone(),
                        access: file.access,
                    })
                    .collect(),
                storage,
            },
            expires_at: "2026-12-10T18:00:00Z".into(),
            signature: Signature::parse(&encode_secret(&[1; 64])).unwrap(),
        })
    }
}

fn claim(method: &str, project: &str) -> Value {
    let mut args = match method {
        "work_claim" => {
            json!({"task_id":"ticket","file_scopes":[{"path":"src/lib.rs","access":"write"}]})
        }
        "work_handoff_accept" => json!({"offer_id":"offer-1"}),
        "work_child_accept" => json!({"delegation_id":"del-1"}),
        _ => json!({"batch_id":"batch","policy_revision":1}),
    };
    args["project_id"] = json!(project);
    if matches!(method, "work_claim" | "batch_claim") {
        args["expected_revision"] = json!(1);
    }
    json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":method,"arguments":args}})
}

fn assert_refusal(reply: &Value, reason: &str) {
    let error = &reply["result"]["structuredContent"]["error"];
    assert_eq!(error["code"], "FILE_ACCESS_REQUIRED", "{reply}");
    assert_eq!(error["details"]["reason"], reason);
    assert!(!error["details"]["next_step"].as_str().unwrap().is_empty());
}

async fn exchange(mcp: &mut Mcp, request: Value, bound: Option<&str>) -> Value {
    let source: Arc<dyn channel::SourceCapture> = Arc::new(ScopeSigner);
    let mut verify = async |_| Ok(None);
    let mut binding =
        channel::LiveBinding::new(bound.map(|_| &source), &mut verify).with_bound_project(bound);
    mcp.exchange_with_dispatch(request, None, async |_| Ok(()), &mut binding)
        .await
}

#[tokio::test]
async fn scoped_claim_preflight_refuses_before_any_http() {
    for (bound, reason) in [
        (None, "workspace_not_bound"),
        (Some("primary"), "workspace_project_mismatch"),
    ] {
        let (session, requests) = fake_server(vec![]).await;
        let reply = exchange(&mut Mcp::new(session), claim("work_claim", "other"), bound).await;
        assert_refusal(&reply, reason);
        assert!(requests.await.unwrap().is_empty());
    }
}

fn catalog(name: &str) -> Value {
    json!({"jsonrpc":"2.0","id":"checklist-catalog","result":{
        "_meta":{"checklist/workspace-project":"primary"},
        "tools":[{"name":name,"annotations":{"readOnlyHint":false},"inputSchema":{"properties":{}}}]
    }})
}

fn success(command: Uuid) -> Value {
    json!({"jsonrpc":"2.0","id":1,"result":{"structuredContent":{
        "command_id":command, "command_outcome":"succeeded"}}})
}

#[tokio::test]
async fn cold_catalog_supplies_bound_project_before_admission() {
    let (session, requests) = fake_server(vec![("200 OK", catalog("work_claim"))]).await;
    let mut mcp = Mcp::new(session);
    let source: Arc<dyn channel::SourceCapture> = Arc::new(ScopeSigner);
    let mut verify = async |_| Ok(None);
    let mut check = channel::LiveBinding::new(Some(&source), &mut verify);
    let reply = mcp
        .exchange_with_dispatch(
            claim("work_claim", "other"),
            None,
            async |_| Ok(()),
            &mut check,
        )
        .await;
    assert_refusal(&reply, "workspace_project_mismatch");
    assert_eq!(requests.await.unwrap()[0].body["method"], "tools/list");
}

#[tokio::test]
async fn fallback_ticket_only_claim_needs_no_stager() {
    let command = Uuid::new_v4();
    let (session, requests) = fake_server(vec![
        ("200 OK", catalog("work_claim")),
        (
            "200 OK",
            json!({"command_id":command,"command_admission":PROOF}),
        ),
        ("200 OK", success(command)),
    ])
    .await;
    let mut request = claim("work_claim", "other");
    request["params"]["arguments"]
        .as_object_mut()
        .unwrap()
        .remove("file_scopes");
    let reply = exchange(&mut Mcp::new(session), request, None).await;
    assert_eq!(reply, success(command));
    assert!(
        requests.await.unwrap()[2].body["params"]["_meta"]
            .get(FILE_SCOPE_PROOF_META)
            .is_none()
    );
}

#[tokio::test]
async fn cross_project_batch_waits_for_frozen_scopes() {
    check_batch(false).await;
    check_batch(true).await;
}

async fn check_batch(scoped: bool) {
    let command = Uuid::new_v4();
    let mut issued = admission(command);
    if !scoped {
        issued["frozen_file_scopes"] = json!([]);
    }
    let mut responses = vec![("200 OK", catalog("batch_claim")), ("200 OK", issued)];
    if !scoped {
        responses.push(("200 OK", success(command)));
    }
    let (session, requests) = fake_server(responses).await;
    let reply = exchange(
        &mut Mcp::new(session),
        claim("batch_claim", "other"),
        Some("primary"),
    )
    .await;
    if scoped {
        assert_refusal(&reply, "workspace_project_mismatch");
    } else {
        assert_eq!(reply, success(command));
    }
    let calls = requests.await.unwrap();
    assert_eq!(calls[1].body["batch_claim"]["project_id"], "other");
    assert_eq!(calls.len(), if scoped { 2 } else { 3 });
}

#[tokio::test]
async fn transfer_accepts_request_and_sign_frozen_scopes_when_non_empty() {
    for (method, kind, target) in [
        ("work_handoff_accept", "handoff", "offer-1"),
        ("work_child_accept", "delegation", "del-1"),
    ] {
        check_transfer(method, kind, target, true, Some("primary")).await;
        check_transfer(method, kind, target, false, None).await;
    }
    check_transfer(
        "work_handoff_accept",
        "handoff",
        "offer-1",
        true,
        Some("other"),
    )
    .await;
}

async fn check_transfer(method: &str, kind: &str, target: &str, scoped: bool, bound: Option<&str>) {
    let command = Uuid::new_v4();
    let mut issued = admission(command);
    if !scoped {
        issued["frozen_file_scopes"] = json!([]);
    }
    let mismatch = scoped && bound == Some("other");
    let mut responses = vec![("200 OK", catalog(method)), ("200 OK", issued)];
    if !mismatch {
        responses.push(("200 OK", success(command)));
    }
    let (session, requests) = fake_server(responses).await;
    let reply = exchange(&mut Mcp::new(session), claim(method, "primary"), bound).await;
    let calls = requests.await.unwrap();
    assert_eq!(
        calls[1].body["transfer_accept"],
        json!({"kind": kind, "project_id": "primary", "target_id": target})
    );
    if mismatch {
        assert_refusal(&reply, "workspace_project_mismatch");
        assert_eq!(calls.len(), 2);
        return;
    }
    assert_eq!(reply, success(command));
    let proof = calls[2].body["params"]["_meta"].get(FILE_SCOPE_PROOF_META);
    assert_eq!(proof.is_some(), scoped);
}
