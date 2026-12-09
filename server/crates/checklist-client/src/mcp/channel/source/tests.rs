use super::*;
use crate::commands::mcp::tests::upload_retry::{PROOF, Request, fake_server, in_flight};
use std::time::Duration;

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
        "binding_scope": scope, "roles": ["worker"], "capabilities": ["work_submit", "attachment_add"],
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
    for missing in ["work_submit", "attachment_add"] {
        let mut binding = root.clone();
        binding.capabilities.remove(missing);
        assert!(!source_enabled(&binding, &Host(true)));
    }
}

#[tokio::test]
async fn source_replay_reuses_the_upload_and_registers_only_after_publication() {
    let (registration, command, upload) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let published = json!({
        "state":"published","object_id":Uuid::new_v4(),"object_version":1,
        "size":1,"sha256":crate::commands::Digest::hash(b"x"),
    });
    let registered = json!({"command_id":registration,"command_outcome":"succeeded"});
    let (mut mcp, requests) =
        pending_source((registration, command, upload), &published, &registered).await;
    let source: Arc<dyn SourceCapture> = Arc::new(Host(true));
    let mut live = async |_| Ok(None);
    let mut check = super::super::LiveBinding::new(Some(&source), &mut live);
    let request = replay_request(command);
    let binding = binding("codex", "codex_container");
    let dispatch = async |id| {
        assert_eq!(id, Some(registration));
        Ok(())
    };
    let short_deadline = Instant::now() + Duration::from_secs(1);
    let refused = broker_exchange(
        &mut mcp,
        &binding,
        &mut check,
        request.clone(),
        short_deadline,
        dispatch,
    )
    .await;
    let data = &refused["result"]["structuredContent"];
    assert_eq!(data["command_id"], json!(command));
    assert_eq!(data["command_outcome"], "unknown");
    assert_eq!(data["error"]["code"], "OBJECT_TRANSFER_IN_FLIGHT");
    assert!(mcp.source_stages.contains_key(&command));
    let reply = broker_exchange(
        &mut mcp,
        &binding,
        &mut check,
        request,
        Instant::now() + Duration::from_secs(5),
        dispatch,
    )
    .await;
    assert_eq!(reply["result"]["structuredContent"], registered);
    assert!(!mcp.source_stages.contains_key(&command));
    assert_publication_then_registration(&requests.await.unwrap(), command, upload, &published);
}

async fn pending_source(
    (registration, command, upload): (Uuid, Uuid, Uuid),
    published: &Value,
    registered: &Value,
) -> (Mcp, tokio::task::JoinHandle<Vec<Request>>) {
    let (session, requests) = fake_server(vec![
        (
            "200 OK",
            json!({"command_id":registration,"command_admission":PROOF}),
        ),
        (
            "200 OK",
            json!({"command_id":command,"command_admission":PROOF}),
        ),
        ("409 Conflict", in_flight(command)),
        (
            "200 OK",
            json!({"command_id":command,"command_outcome":"succeeded","data":published}),
        ),
        ("200 OK", registered.clone()),
    ])
    .await;
    let mut mcp = Mcp::new(session);
    let mut live = async |_| Ok(None);
    let mut check = super::super::LiveBinding::new(None, &mut live);
    let (selection, _) = parse_selection(&replay_request(command), &json!(1)).unwrap();
    let admission = mcp.session.admit().await.unwrap();
    let commit = super::super::source_upload::UploadCommit::prepare(
        &mcp.session,
        &upload.to_string(),
        &mut check,
    )
    .await
    .unwrap();
    mcp.source_stages.insert(
        command,
        PendingCapture {
            selection,
            registration: admission,
            upload: UploadedSource {
                commit,
                details: json!({"bytes":1}),
                expected: serde_json::from_value(published.clone()).unwrap(),
            },
        },
    );
    (mcp, requests)
}

fn assert_publication_then_registration(
    requests: &[Request],
    command: Uuid,
    upload: Uuid,
    published: &Value,
) {
    for commit in &requests[2..4] {
        assert_eq!(
            commit.path,
            format!("/v1/projects/project/uploads/{upload}/commit")
        );
        assert!(
            commit
                .headers
                .contains(&format!("checklist-command-id: {command}\r\n"))
        );
        assert!(
            commit
                .headers
                .contains(&format!("checklist-command-admission: {PROOF}\r\n"))
        );
    }
    assert_eq!(requests[4].path, "/v1/commands/source_capture_register");
    assert_eq!(requests[4].body["object_id"], published["object_id"]);
}

fn replay_request(command: Uuid) -> Value {
    json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":SOURCE_TOOL,
        "_meta":{super::super::super::COMMAND_ID:command},
        "arguments":{"project_id":"project","task_id":"task","attempt_id":"attempt",
                     "ticket_revision":1,"attempt_revision":1}
    }})
}
