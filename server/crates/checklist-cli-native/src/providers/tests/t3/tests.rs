use super::{
    verification::{BackingConversation, RELAY_UNAVAILABLE, show_result, verify_backing},
    *,
};
use checklist_client::commands::BrokerBinding;
use std::{
    cell::{Cell, RefCell},
    collections::BTreeSet,
};

const PROMPT: &str = "Prompt with literal $(exit 5) and \"quotes\".\n";

fn permission() -> LaunchPermission {
    LaunchPermission {
        prompt: PROMPT.into(),
        window: Duration::from_millis(MAX_LAUNCH_WINDOW_MS),
    }
}

pub(super) fn runtime() -> Runtime {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/providers/tests/t3");
    Runtime {
        binding: Binding {
            machine_id: "fixture-machine".into(),
            t3_project_id: "fixture-project".into(),
            environment_id: "fixture-environment".into(),
            workspace_identity: Digest::hash(b"fixture workspace"),
            provider: "codex".into(),
            provider_instance_id: "test-codex".into(),
            model: "test-model".into(),
        },
        program: dir.join("fixture.sh"),
        base_dir: dir.clone(),
        workspace: dir,
        approved_origin: "https://t3.fixture.invalid".into(),
    }
}

fn lease_job(runtime: &Runtime) -> Job {
    let lease = "81000000-0000-4000-8000-000000000006";
    let value = json!({
        "kind":"t3_thread_start",
        "project_id":"checklist-fixture",
        "task_id":"ticket",
        "expected_revision":"7",
        "binding":runtime.binding,
        "binding_digest":Digest::canonical(&runtime.binding).unwrap(),
        "operation_id":lease,
        "job_id":lease,
        "lease_owner":lease,
        "lease_epoch":"3",
        "machine_generation":"2",
    });
    let job: Job = serde_json::from_value(value).unwrap();
    assert!(job.valid());
    job
}

impl LaunchFence for Runtime {
    fn current(&self) -> Option<&Runtime> {
        Some(self)
    }
}

struct Change<'a> {
    approved: &'a Runtime,
    changed: &'a Runtime,
    switch: Cell<bool>,
}

impl LaunchFence for Change<'_> {
    fn current(&self) -> Option<&Runtime> {
        Some(if self.switch.get() {
            self.changed
        } else {
            self.approved
        })
    }
}

#[tokio::test]
async fn t3_never_writes_prompt_if_fence_is_lost_at_spawn() {
    struct ClosingFence {
        runtime: Runtime,
        reads: Cell<usize>,
    }
    impl LaunchFence for ClosingFence {
        fn current(&self) -> Option<&Runtime> {
            let reads = self.reads.get() + 1;
            self.reads.set(reads);
            (reads < 5).then_some(&self.runtime)
        }
    }

    let fence = ClosingFence {
        runtime: runtime(),
        reads: Cell::new(0),
    };
    let job = lease_job(&fence.runtime);
    let outcome = start(&job, Some(&fence), async || Ok(Some(permission())))
        .await
        .unwrap();
    assert_eq!(
        outcome,
        Some(Outcome::Refused {
            reason: "launch_fence_unavailable"
        })
    );
}

#[tokio::test]
async fn t3_launch_sends_only_the_authorized_stdin_and_verified_target() {
    let runtime = runtime();
    let job = lease_job(&runtime);
    let outcome = start(&job, Some(&runtime), async || Ok(Some(permission())))
        .await
        .unwrap();
    assert_eq!(
        outcome,
        Some(Outcome::Started {
            thread_id: "fixture-thread".into(),
            t3_project_id: "fixture-project".into(),
        })
    );
    assert!(show(&runtime, "fixture-thread").await.is_some());
}

#[tokio::test]
async fn t3_refuses_each_binding_change_before_authorization_and_after_its_reply() {
    let approved = runtime();
    let job = lease_job(&approved);
    for field in ["environment", "workspace", "provider", "instance", "model"] {
        let mut changed = approved.clone();
        match field {
            "environment" => changed.binding.environment_id = "other-environment".into(),
            "workspace" => {
                changed.binding.workspace_identity = Digest::hash(b"other workspace");
            }
            "provider" => changed.binding.provider = "claude".into(),
            "instance" => changed.binding.provider_instance_id = "other-codex".into(),
            "model" => changed.binding.model = "other-model".into(),
            _ => unreachable!(),
        }
        let refused = Some(Outcome::Refused {
            reason: "target_changed",
        });
        assert_eq!(
            start(&job, Some(&changed), async || {
                panic!("no authorization may be requested for {field}")
            })
            .await
            .unwrap(),
            refused,
        );
        let fence = Change {
            approved: &approved,
            changed: &changed,
            switch: Cell::new(false),
        };
        assert_eq!(
            start(&job, Some(&fence), async || {
                fence.switch.set(true);
                Ok(Some(permission()))
            })
            .await
            .unwrap(),
            refused,
        );
    }
}

#[tokio::test]
async fn t3_refuses_no_fence_unsupported_version_or_lost_authorization() {
    let mut runtime = runtime();
    let job = lease_job(&runtime);
    assert_eq!(
        start(&job, None, async || panic!("no runtime fence"))
            .await
            .unwrap(),
        Some(Outcome::Unavailable {
            reason: "launch_fence_unavailable",
        })
    );
    let recovery = start(&job, Some(&runtime), async || Err(Error::Network)).await;
    assert_eq!(recovery, Err(Error::Network));
    let refused = start(&job, Some(&runtime), async || Ok(None))
        .await
        .unwrap();
    assert_eq!(refused, None);
    runtime.program = "/usr/bin/true".into();
    assert_eq!(
        start(&job, Some(&runtime), async || panic!(
            "unrecognized version"
        ))
        .await
        .unwrap(),
        Some(Outcome::Unavailable {
            reason: "cli_version_unsupported",
        })
    );
}

#[tokio::test]
async fn t3_replays_only_exact_observation_after_a_lost_reply() {
    let runtime = runtime();
    let job = lease_job(&runtime);
    let observed = RefCell::new(Vec::<Value>::new());
    start_job(&job, Some(&runtime), async |request| {
        let mut observed = observed.borrow_mut();
        let next = match observed.len() {
            0 => {
                assert_eq!(request["kind"], "t3_thread_start_authorize");
                Ok(json!({"data":{"prompt":PROMPT,"launch_within_ms":30_000}}))
            }
            1 => {
                assert_eq!(request["kind"], "t3_thread_start_result");
                assert_eq!(request["outcome"]["thread_id"], "fixture-thread");
                Err(Error::Network)
            }
            2 => {
                assert_eq!(request, observed[1]);
                Ok(json!({"data":{"state":"recorded"}}))
            }
            3 => {
                assert_eq!(request["kind"], "t3_thread_verified");
                assert_eq!(request["thread_id"], "fixture-thread");
                Err(Error::Protocol("fixture response interrupted"))
            }
            4 => {
                assert_eq!(request, observed[3]);
                Ok(json!({"data":{"state":"recorded"}}))
            }
            _ => panic!("unexpected repeated host request"),
        };
        observed.push(request);
        next
    })
    .await
    .unwrap();
    assert_eq!(observed.borrow().len(), 5);
}

#[tokio::test]
async fn t3_observation_retry_is_bounded_and_excludes_explicit_refusals() {
    let calls = Cell::new(0);
    let request = json!({"kind":"t3_thread_start_result"});
    let offline = async |body| {
        assert_eq!(body, request);
        calls.set(calls.get() + 1);
        Err(Error::Network)
    };
    assert_eq!(
        report_observation(&offline, request.clone()).await,
        Err(Error::Network)
    );
    assert_eq!(calls.get(), 2);
    let denied = async |_| {
        calls.set(calls.get() + 1);
        Ok(json!({"error":{"code":"FORBIDDEN","details":{}}}))
    };
    assert!(report_observation(&denied, request).await.is_err());
    assert_eq!(calls.get(), 3);
}

#[tokio::test]
async fn t3_recognizes_server_refusal_without_dispatch_or_auth_retry() {
    let runtime = runtime();
    let job = lease_job(&runtime);
    let calls = Cell::new(0);
    let refusal =
        json!({"data":{"state":"refused","code":"T3_BINDING_CHANGED","reason":"target_changed"}});
    start_job(&job, Some(&runtime), async |request: Value| {
        assert_eq!(request["kind"], "t3_thread_start_authorize");
        calls.set(calls.get() + 1);
        Ok(refusal.clone())
    })
    .await
    .unwrap();
    assert_eq!(calls.get(), 1);
    let result = start_job(&job, Some(&runtime), async |request: Value| {
        assert_eq!(request["kind"], "t3_thread_start_authorize");
        calls.set(calls.get() + 1);
        Err(Error::Network)
    })
    .await;
    assert_eq!(result, Err(Error::Network));
    assert_eq!(calls.get(), 2);
    assert!(launch_permission(json!({"data":{"state":"refused","prompt":PROMPT}})).is_err());
}

#[tokio::test]
async fn t3_delayed_permit_expires_before_cli_spawn() {
    let runtime = runtime();
    let job = lease_job(&runtime);
    let calls = Cell::new(0);
    start_job(&job, Some(&runtime), async |request: Value| {
        let call = calls.get();
        calls.set(call + 1);
        match call {
            0 => {
                assert_eq!(request["kind"], "t3_thread_start_authorize");
                tokio::time::sleep(Duration::from_millis(10)).await;
                Ok(json!({"data":{"prompt":PROMPT,"launch_within_ms":1}}))
            }
            1 => {
                assert_eq!(request["kind"], "t3_thread_start_result");
                assert_eq!(
                    request["outcome"],
                    json!({"state":"refused","reason":"launch_fence_unavailable"})
                );
                Ok(json!({"data":{"state":"recorded"}}))
            }
            _ => panic!("an expired permit cannot start or verify a thread"),
        }
    })
    .await
    .unwrap();
    assert_eq!(calls.get(), 2);
}

#[test]
fn t3_permit_requires_a_positive_bounded_launch_window() {
    assert!(launch_permission(json!({"data":{"prompt":PROMPT}})).is_err());
    for raw in [json!(0), json!(-1), json!(30_001), json!("100")] {
        assert!(
            launch_permission(json!({"data":{"prompt":PROMPT,"launch_within_ms":raw}})).is_err()
        );
    }
    let approved = launch_permission(json!({"data":{"prompt":PROMPT,"launch_within_ms":30_000}}))
        .unwrap()
        .unwrap();
    assert_eq!(approved.window, Duration::from_secs(30));
}

#[test]
fn t3_lease_requires_the_exact_canonical_binding_and_address() {
    let runtime = runtime();
    let mut job = lease_job(&runtime);
    job.binding.model = "unapproved-model".into();
    assert!(!job.valid());
    job.binding.model.clone_from(&runtime.binding.model);
    assert!(job.valid());
    job.lease.lease_owner = Uuid::nil();
    assert!(!job.valid());
    assert!(!revision("+3"));
    assert!(!revision("03"));
}

#[test]
fn t3_malformed_or_mismatched_start_is_an_unknown_effect() {
    let binding = runtime().binding;
    let unknown = Outcome::Unknown {
        reason: "launch_result_invalid",
    };
    for output in [
        "wrong",
        r#"{"threadId":"fixture-thread","projectId":"fixture-project"}"#,
        r#"{"threadId":"fixture-thread","projectId":"fixture-project","runId":3}"#,
        r#"{"threadId":"fixture-thread","projectId":"other-project","runId":null}"#,
        r#"{"threadId":"../sibling","projectId":"fixture-project","runId":null}"#,
        r#"{"threadId":"--version","projectId":"fixture-project","runId":null}"#,
        r#"{"threadId":"t1","threadId":"t2","projectId":"fixture-project","runId":null}"#,
    ] {
        assert_eq!(
            start_result(output.as_bytes(), &binding),
            unknown,
            "{output}"
        );
    }
    let mut changed = binding.clone();
    changed.t3_project_id = "prój".into();
    assert_eq!(
        start_result(
            "{\"threadId\":\"t1\",\"projectId\":\"pro\u{301}j\",\"runId\":null}".as_bytes(),
            &changed,
        ),
        unknown,
    );
}

#[test]
fn t3_show_refuses_wrong_identity_and_omits_unsafe_links() {
    let runtime = runtime();
    let mut value = json!({
        "thread": {
            "threadId":"fixture-thread",
            "projectId":"fixture-project",
            "providerInstanceId":"test-codex",
            "model":"test-model",
            "status":"idle",
            "activeRunId":null,
            "link":"https://t3.fixture.invalid/threads/fixture-environment/fixture-thread"
        },
        "messages":[],
        "error":null
    });
    let check = |value: Value| {
        show_result(
            &serde_json::to_vec(&value).unwrap(),
            &runtime,
            "fixture-thread",
        )
    };
    assert!(check(value.clone()).unwrap().link.is_some());
    for (field, replacement) in [
        ("threadId", "another-valid-thread"),
        ("projectId", "other-project"),
        ("providerInstanceId", "different-codex"),
        ("model", "different-model"),
        ("status", "unsupported"),
    ] {
        let mut changed = value.clone();
        changed["thread"][field] = json!(replacement);
        assert!(check(changed).is_none(), "{field}");
    }
    for link in [
        "https://t3.fixture.invalid/threads/fixture-environment/fixture-thread?auth=example",
        "https://t3.fixture.invalid/threads/other-environment/fixture-thread",
        "https://other.fixture.invalid/threads/fixture-environment/fixture-thread",
        "[Fixture thread](t3-thread://v2/fixture-environment/fixture-thread)",
    ] {
        let mut changed = value.clone();
        changed["thread"]["link"] = json!(link);
        assert!(check(changed).unwrap().link.is_none());
    }
    value["messages"] = json!([{"text":"unexpected fixture output"}]);
    assert!(check(value).is_none());
}

#[tokio::test]
async fn t3_valid_thread_and_copied_attribution_cannot_bind_a_sibling_broker() {
    let runtime = runtime();
    let mut peer = broker_binding();
    let mut source = BackingConversation {
        binding_digest: Digest::canonical(&runtime.binding).unwrap(),
        thread_id: "fixture-thread".into(),
        broker_binding_digest: Digest::canonical(&peer).unwrap(),
    };
    assert!(verify_backing(&runtime, &peer, &source).await.is_some());
    peer.conversation = "2b000000-0000-4000-8000-000000000002".into();
    assert!(verify_backing(&runtime, &peer, &source).await.is_none());
    source.broker_binding_digest = Digest::canonical(&peer).unwrap();
    source.thread_id = "other-valid-thread".into();
    assert!(verify_backing(&runtime, &peer, &source).await.is_none());
    source.thread_id = "fixture-thread".into();
    peer.root_fingerprint = Digest::hash(b"sibling workspace");
    source.broker_binding_digest = Digest::canonical(&peer).unwrap();
    assert!(verify_backing(&runtime, &peer, &source).await.is_none());
    assert_eq!(RELAY_UNAVAILABLE, "pending_queue_unverified");
}

pub(super) fn broker_binding() -> BrokerBinding {
    BrokerBinding {
        provider: "codex".into(),
        native_installation: "fixture-installation".into(),
        conversation: "2b000000-0000-4000-8000-000000000001".into(),
        subagent: None,
        parent_session: None,
        workspace_id: "fixture-workspace".into(),
        root_ref: "root".into(),
        root_fingerprint: Digest::hash(b"fixture workspace"),
        binding_scope: "codex_cli".into(),
        roles: ["worker".into()].into(),
        capabilities: BTreeSet::new(),
    }
}
