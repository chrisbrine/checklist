//! Machine access rotation while native writes wait for the project fence.
pub(crate) use checklist_difftest_support::identity as fixtures;

use checklist_domain::identity::{Digest, Permission};
use checklist_store_core::{AuthError, lock_project_work};
use checklist_store_identity::{Credentials, RefreshFinish};
use checklist_store_native_service::{
    desktop_observations::{
        DeliveryResult, DesktopProvider, LeaseAction, Observation, ProcessProof, RegistryProof,
        RelayResult, Target,
    },
    native_handoff::Observation as Handoff,
};
use fixtures::{Fixture, Key, MACHINE_ID, PROJECT, machine_approval, native_binding};
use serde_json::{Value, json};
use std::time::Duration;
use uuid::Uuid;

struct Case {
    fixture: Fixture,
    key: Key,
    machine: Credentials,
    target: Target,
}

impl Case {
    async fn new(provider: DesktopProvider) -> Self {
        let fixture = Fixture::new().await;
        fixture.store.prepare_event_window().await.unwrap();
        let mut binding = native_binding();
        binding.provider = provider.name().into();
        binding.binding_scope = provider.desktop_scope().expect("desktop scope").into();
        binding.conversation = Uuid::new_v4().to_string();
        binding.capabilities = ["session_inbox".into()].into();
        let mut approval = machine_approval(Permission::Write);
        approval.providers = [binding.provider.clone()].into();
        approval.workspaces[0].binding_scope = binding.binding_scope.clone();
        approval.workspaces[0].capabilities = binding.capabilities.clone();
        let key = Key::new();
        let machine = fixture
            .enroll_approved_machine(MACHINE_ID, &key, approval)
            .await;
        let agent = fixture.agent(&key, &machine, &binding).await;
        let target = Target {
            project_id: PROJECT.into(),
            session_id: agent.issuer_id,
            recipient_generation: 1,
            installation: binding.native_installation,
            conversation: binding.conversation.parse().unwrap(),
            provider,
        };
        Self {
            fixture,
            key,
            machine,
            target,
        }
    }

    async fn rotate(&self) -> Credentials {
        let service = &self.fixture.service;
        let presented = &self.machine.refresh_token;
        let mut envelope = service.refresh_challenge(presented).await.unwrap().envelope;
        envelope.command_id = Uuid::new_v4();
        service
            .finish_refresh(
                presented,
                RefreshFinish {
                    challenge_id: envelope.challenge_id,
                    command_id: envelope.command_id,
                    signature: self.key.sign(&envelope),
                    binding: None,
                },
            )
            .await
            .unwrap()
    }

    async fn assert_rotation(&mut self, operation: Write, fresh: Fresh) {
        let mut lock = self.fixture.pool.begin().await.unwrap();
        lock_project_work(&mut lock, PROJECT).await.unwrap();
        let blocker: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *lock)
            .await
            .unwrap();
        let request = operation.run(self, &self.machine.access_token);
        let refresh = async {
            tokio::time::timeout(
                Duration::from_secs(5),
                wait_for_project_lock(&self.fixture, blocker),
            )
            .await
            .expect("request authenticated and reached the project work fence");
            let next = tokio::time::timeout(Duration::from_secs(5), self.rotate())
                .await
                .expect("refresh must not wait on the project work lock");
            lock.commit().await.unwrap();
            next
        };
        let (old, next) = tokio::join!(request, refresh);
        assert!(
            matches!(old, Err(AuthError::Unauthenticated)),
            "{operation:?}: {old:?}"
        );
        match fresh {
            Fresh::NoJob => assert!(
                operation
                    .run(self, &next.access_token)
                    .await
                    .unwrap()
                    .is_null()
            ),
            Fresh::Closure => assert_eq!(
                operation.run(self, &next.access_token).await.unwrap()["state"],
                "ended"
            ),
            Fresh::DomainError => {
                assert!(
                    matches!(
                        operation.run(self, &next.access_token).await,
                        Err(AuthError::Store(_))
                    ),
                    "{operation:?}"
                );
            }
        }
        self.machine = next;
    }
}

async fn wait_for_project_lock(fixture: &Fixture, blocker: i32) {
    loop {
        let waiting: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE pid<>pg_backend_pid()
               AND query LIKE '%project_work_fences%' AND $1=ANY(pg_blocking_pids(pid)))",
        )
        .bind(blocker)
        .fetch_one(&fixture.pool)
        .await
        .unwrap();
        if waiting {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[derive(Debug)]
enum Write {
    Lease(Value),
    Result(Uuid, DeliveryResult),
    Observation(Value),
    Handoff(Value),
}

impl Write {
    async fn run(&self, case: &Case, bearer: &str) -> Result<Value, AuthError> {
        let service = &case.fixture.service;
        let target = &case.target;
        match self {
            Self::Lease(action) => {
                service
                    .desktop_lease(
                        bearer,
                        target,
                        serde_json::from_value::<LeaseAction>(action.clone()).unwrap(),
                    )
                    .await
            }
            Self::Result(id, result) => service.desktop_result(bearer, target, *id, result).await,
            Self::Observation(observation) => {
                service
                    .desktop_observation(
                        bearer,
                        target,
                        serde_json::from_value(observation.clone()).unwrap(),
                    )
                    .await
            }
            Self::Handoff(observation) => {
                service
                    .native_handoff_observe(
                        bearer,
                        target,
                        serde_json::from_value::<Handoff>(observation.clone()).unwrap(),
                    )
                    .await
            }
        }
    }
}

enum Fresh {
    NoJob,
    Closure,
    DomainError,
}

#[checklist_test_pg::pg_test]
async fn machine_rotation_during_lease_claim_admit_release_and_result() {
    let mut case = Case::new(DesktopProvider::Claude).await;
    case.assert_rotation(Write::Lease(json!({"action":"claim"})), Fresh::NoJob)
        .await;
    let delivery_id = Uuid::new_v4();
    let lease = Uuid::new_v4();
    for action in ["admit", "release"] {
        case.assert_rotation(
            Write::Lease(json!({"action":action,"delivery_id":delivery_id,"lease":lease})),
            Fresh::DomainError,
        )
        .await;
    }
    let result = DeliveryResult {
        lease,
        intent: Uuid::new_v4(),
        result: RelayResult::Refused,
    };
    case.assert_rotation(Write::Result(delivery_id, result), Fresh::DomainError)
        .await;
}

#[checklist_test_pg::pg_test]
async fn machine_rotation_during_claude_observations_including_closure() {
    let mut case = Case::new(DesktopProvider::Claude).await;
    let delivery = Uuid::new_v4();
    let message = Uuid::new_v4();
    let intent = Uuid::new_v4();
    for observation in [
        json!({"kind":"claude_status","delivery_id":delivery,"intent":intent,
            "original_message_id":message,"status":"held"}),
        json!({"kind":"claude_reply","delivery_id":delivery,"intent":intent,
            "original_message_id":message,"body":"Fixture reply"}),
    ] {
        case.assert_rotation(Write::Observation(observation), Fresh::DomainError)
            .await;
    }
    let closure = Observation::Closure {
        process: ProcessProof::Gone {
            digest: Digest::hash(b"fixture process"),
        },
        registry: RegistryProof::Absent {
            digest: Digest::hash(b"fixture registry"),
        },
    };
    case.assert_rotation(Write::Observation(json!(closure)), Fresh::Closure)
        .await;
}

#[checklist_test_pg::pg_test]
async fn machine_rotation_during_codex_observations_including_handoff() {
    let mut case = Case::new(DesktopProvider::Codex).await;
    let delivery = Uuid::new_v4();
    let intent = Uuid::new_v4();
    for extra in [
        json!({"kind":"codex_queue","queue":"pending"}),
        json!({"kind":"codex_reserve_open"}),
        json!({"kind":"codex_open_result","outcome":"refused"}),
    ] {
        let mut observation = json!({"delivery_id":delivery,"intent":intent,"item_id":"fixture"});
        observation
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        case.assert_rotation(Write::Observation(observation), Fresh::DomainError)
            .await;
    }
    for handoff in [
        json!({"kind":"codex_handoff_start","task_id":"fixture-ticket",
            "attempt_id":Uuid::new_v4(),"outcome":{"state":"unavailable"}}),
        json!({"kind":"codex_handoff_owner_send","task_id":"fixture-ticket",
            "preparation_id":Uuid::new_v4()}),
    ] {
        case.assert_rotation(Write::Handoff(handoff), Fresh::DomainError)
            .await;
    }
}
