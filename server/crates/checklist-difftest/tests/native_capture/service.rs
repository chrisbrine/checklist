use super::identity_fixture::{Fixture, Key, MACHINE_ID, PROJECT, RECOVERY_TEST_KEY};
use super::source_capture;
use checklist_domain::identity::{
    Audience, BrokerBinding, Digest, Envelope, MachineApproval, Origin, Permission,
    WorkspaceApproval,
};
use checklist_object_operations::backend::Maintenance;
use checklist_store_admission::{
    Access, Admission, Authorize, Caller, Command, CommandDigest, IssuerKind, Operation,
    OperationState, Receipt, ReceiptBody, ReceiptOutcome, RemovalScope, Scope, Terminal,
};
use checklist_store_core::Error;
use checklist_store_identity::Credentials;
use checklist_store_projects::ReadError;
use checklist_store_runtime::identity::{IdentityService, Mutation};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::sync::Arc;
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

const ORIGIN: &str = "https://identity.example";
const CAPABILITIES: &[&str] = &[
    "work_claim",
    "work_takeover",
    "task_context",
    "task_get",
    "batch_complete_passing",
    "work_submit",
    "attachment_add",
    "attachment_read",
    "review_context",
    "review_record",
    "review_evidence_add",
    "human_request_create",
    "human_request_revise",
];

#[path = "approval.rs"]
mod approval;
#[path = "container.rs"]
mod container;
#[path = "journey.rs"]
mod journey;
#[path = "recovery.rs"]
mod recovery;
pub(super) use approval::exercise_mixed_approval;
pub(super) use container::exercise_container;
pub(super) use journey::exercise;
pub(super) use recovery::source_backed_submit_recaptures_after_takeover;

async fn load_under_fence(
    fixture: &Fixture,
    task: &str,
    attempt: &str,
    capture: &str,
    verified: &[source_capture::ArchiveVerification],
) -> Result<Value, ReadError> {
    let mut db = fixture.pool.begin().await.unwrap();
    checklist_store_core::lock_project_work(&mut db, PROJECT)
        .await
        .unwrap();
    let result = source_capture::load_record(
        &mut db,
        source_capture::CaptureTarget {
            project: PROJECT,
            task,
            attempt,
            capture,
        },
        verified,
        true,
    )
    .await;
    db.commit().await.unwrap();
    result
}

async fn assert_missing_target(
    fixture: &Fixture,
    task: &str,
    attempt: &str,
    capture: &str,
    backend: &Maintenance,
) {
    // All database rows still pass availability and exact-version checks.
    let hold = hold_capture(fixture, task, attempt, capture).await;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    let verified = [hold.verify(backend, deadline).await];
    let details = stale_details(
        Err(load_under_fence(fixture, task, attempt, capture, &verified)
            .await
            .unwrap_err()),
        "archive_unverified",
    );
    assert_eq!(details["actual"]["state"], "object_missing");
    let details = stale_details(
        Err(load_under_fence(fixture, task, attempt, capture, &[])
            .await
            .unwrap_err()),
        "archive_unverified",
    );
    assert_eq!(details["actual"]["state"], "check_missing");
    hold.release(&mut fixture.pool.acquire().await.unwrap())
        .await
        .unwrap();
}

async fn hold_capture(
    fixture: &Fixture,
    task: &str,
    attempt: &str,
    capture: &str,
) -> source_capture::ArchiveHold {
    let mut db = fixture.pool.begin().await.unwrap();
    let hold = source_capture::hold_record(&mut db, PROJECT, task, attempt, capture)
        .await
        .unwrap()
        .unwrap();
    db.commit().await.unwrap();
    hold
}

// The shared dispatcher owns bearer/role plumbing. This fixture uses the same
// pre-admission callback and Store's real receipt, issuer and grant locks.
struct RegistrationPolicy;

impl Authorize for RegistrationPolicy {
    fn prepares_new(&self) -> bool {
        true
    }

    async fn prepare_new(&self, db: &mut PgConnection) -> Result<(), Error> {
        checklist_store_core::lock_project_work(db, PROJECT).await
    }

    async fn authorize(
        &self,
        _: &mut PgConnection,
        _: Caller<'_>,
        scope: Scope<'_>,
        access: Access<'_>,
    ) -> Result<(), Error> {
        assert_eq!(scope.project(), Some(PROJECT));
        assert_eq!(
            access,
            Access::Command {
                method: source_capture::METHOD
            }
        );
        Ok(())
    }
}

async fn register(
    fixture: &Fixture,
    worker: &Credentials,
    origin: &Origin,
    args: &Value,
    mutation: Mutation<'_>,
) -> Result<Receipt, ReadError> {
    let subject = fixture
        .service
        .authenticate(&worker.access_token, Audience::Agent)
        .await?;
    assert!(
        fixture
            .service
            .agent_has_action(
                &worker.access_token,
                checklist_store_runtime::source_capture::ACTION
            )
            .await?
    );
    let registration = checklist_store_runtime::source_capture::Registration::new(
        &fixture.service,
        origin,
        &worker.access_token,
        PROJECT,
        args,
        &mutation,
    )
    .await?;
    let (principal, grant_generation, authority_epoch): (String, i64, i64) = sqlx::query_as(
        "SELECT b.principal::text,g.generation::bigint,i.authority_epoch::bigint
         FROM checklist.issuer_bindings b JOIN checklist.project_grants g ON g.issuer_id=b.id
         CROSS JOIN checklist.installation i WHERE b.id=$1 AND g.project_id=$2 AND i.singleton",
    )
    .bind(subject.issuer_id())
    .bind(PROJECT)
    .fetch_one(&fixture.pool)
    .await?;
    let command = Command {
        caller: Caller::Issuer {
            principal: &principal,
            id: subject.issuer_id(),
            kind: IssuerKind::AgentSession,
            generation: subject.generation(),
            authority_epoch,
        },
        scope: Scope::Project {
            id: PROJECT,
            grant_generation,
        },
        method: source_capture::METHOD,
        wire_id: mutation.command_id,
        proof: mutation.admission,
        digest: CommandDigest::from_normalized(source_capture::METHOD, Some(PROJECT), args)?,
        legacy_digest: None,
        removal_scope: RemovalScope::Project,
        removes_content: false,
    };
    Ok(fixture
        .store
        .submit(&command, &RegistrationPolicy, async |db| {
            registration.apply(db).await
        })
        .await?)
}

async fn replace_claim_during_registration(
    fixture: &Fixture,
    replacement: &Credentials,
    old_claim: &Value,
    registering: impl Future<Output = Result<Receipt, ReadError>>,
) {
    let mut db = fixture.pool.begin().await.unwrap();
    checklist_store_core::lock_project_work(&mut db, PROJECT)
        .await
        .unwrap();
    let blocker: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *db)
        .await
        .unwrap();
    let waiting = async {
        loop {
            let blocked: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM pg_stat_activity WHERE $1=ANY(pg_blocking_pids(pid))
                 AND query LIKE '%project_work_fences%')",
            )
            .bind(blocker)
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
            if blocked {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    };
    tokio::pin!(registering);
    tokio::select! {
        _ = &mut registering => panic!("registration bypassed the project fence"),
        _observed = tokio::time::timeout(std::time::Duration::from_secs(5), waiting) =>
            _observed.expect("registration waits on the project work fence"),
    }
    replace_claim(&mut db, replacement, old_claim).await;
    db.commit().await.unwrap();
    assert_failure(registering.await, "STALE_CLAIM");
}

async fn replace_claim(db: &mut PgConnection, replacement: &Credentials, old_claim: &Value) {
    // The waiting admission must leave both authority rows available to the
    // holder of the project fence.
    sqlx::query("SELECT 1 FROM checklist.issuer_bindings b JOIN checklist.project_grants g ON g.issuer_id=b.id
                 WHERE b.id=$1 AND g.project_id=$2 FOR UPDATE OF b,g NOWAIT")
        .bind(old_claim["session_id"].as_str().unwrap()).bind(PROJECT)
        .fetch_one(&mut *db).await.unwrap();
    let principal: String =
        sqlx::query_scalar("SELECT principal::text FROM checklist.issuer_bindings WHERE id=$1")
            .bind(&replacement.issuer_id)
            .fetch_one(&mut *db)
            .await
            .unwrap();
    let args = json!({"task_id":old_claim["task"]["id"],"expected_revision":old_claim["task"]["revision"],
        "reason":"Synthetic claim replacement"});
    let prepared = checklist_store_authority::prepare(db, "work_takeover", PROJECT, &args, None)
        .await
        .unwrap();
    let taken = checklist_store_runtime::authority::apply(
        db,
        &prepared,
        "work_takeover",
        &args,
        checklist_store_runtime::authority::Subject::Agent {
            session: &replacement.issuer_id,
            principal: &principal,
            generation: replacement.issuer_generation.parse().unwrap(),
        },
        None,
    )
    .await
    .unwrap();
    assert_ne!(taken.outcome["id"], old_claim["id"]);
}

async fn enroll(
    fixture: &Fixture,
    capture: &Value,
) -> (Key, Credentials, Credentials, Credentials) {
    let key = Key::new();
    let mut binding: BrokerBinding = serde_json::from_value(capture["binding"].clone()).unwrap();
    binding.capabilities = CAPABILITIES.iter().map(|name| (*name).into()).collect();
    binding.roles.insert("reviewer".into());
    let approval = MachineApproval {
        host: None,
        providers: [binding.provider.clone()].into(),
        workspaces: vec![WorkspaceApproval {
            id: binding.workspace_id.clone(),
            project_id: PROJECT.into(),
            root_ref: binding.root_ref.clone(),
            root_fingerprint: binding.root_fingerprint,
            binding_scope: binding.binding_scope.clone(),
            permission: Permission::Write,
            capabilities: binding.capabilities.clone(),
        }],
    };
    let machine = fixture
        .enroll_approved_machine(MACHINE_ID, &key, approval)
        .await;
    let worker = fixture.agent(&key, &machine, &binding).await;
    binding.conversation = Uuid::new_v4().to_string();
    binding.native_installation = Uuid::new_v4().to_string();
    let reviewer = fixture.agent(&key, &machine, &binding).await;
    (key, machine, worker, reviewer)
}

async fn seed(fixture: &Fixture) -> String {
    let mut db = fixture.pool.begin().await.unwrap();
    sqlx::query("INSERT INTO checklist.project_work_fences(project_id) VALUES($1)")
        .bind(PROJECT)
        .execute(&mut *db)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO checklist.epics(project_id,id,key,revision,name)
        VALUES($1,'epic','ID-E1',1,'Synthetic')",
    )
    .bind(PROJECT)
    .execute(&mut *db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
        SELECT $1,name,1,name,name,position FROM unnest(ARRAY['queued','active','review','blocked','done'])
        WITH ORDINALITY AS s(name,position)")
        .bind(PROJECT).execute(&mut *db).await.unwrap();
    let task = insert_task(&mut db).await;
    db.commit().await.unwrap();
    fixture.store.prepare_event_window().await.unwrap();
    task
}

async fn insert_task(db: &mut PgConnection) -> String {
    let task = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness,kind,details)
        VALUES($1,$2,$2,1,'epic','queued','Synthetic Git capture','ready','question',
            '{\"acceptance_revision\":1,\"acceptance\":[]}')")
        .bind(PROJECT).bind(&task).execute(db).await.unwrap();
    task
}

fn attested(
    fixture: &Fixture,
    machine: &Credentials,
    key: &Key,
    admission: &Admission,
    report: Value,
) -> Value {
    let installation = fixture.store.identity();
    let expires_at = (OffsetDateTime::now_utc().replace_nanosecond(0).unwrap()
        + Duration::seconds(30))
    .format(&Rfc3339)
    .unwrap();
    let envelope = Envelope {
        v: 1,
        purpose: "source_capture".into(),
        server_id: installation.server_id,
        incarnation: installation.incarnation,
        origin: ORIGIN.into(),
        issuer_id: machine.issuer_id.clone(),
        issuer_generation: machine.issuer_generation.clone(),
        challenge_id: admission.command_id.as_uuid(),
        challenge_nonce: admission.proof().strip_prefix("v1.").unwrap().into(),
        expires_at: expires_at.clone(),
        method: source_capture::METHOD.into(),
        project_id: Some(PROJECT.into()),
        command_id: admission.command_id.as_uuid(),
        payload_sha256: Digest::canonical(&report).unwrap(),
    };
    json!({"report":report, "expires_at":expires_at, "signature":key.wire_signature(&envelope)})
}

fn configure_backend(fixture: &mut Fixture, backend: &Maintenance) {
    let (service, operator) = IdentityService::new(
        fixture.store.clone(),
        Origin::parse(ORIGIN).unwrap(),
        RECOVERY_TEST_KEY,
        1,
    )
    .unwrap();
    fixture.service = Arc::new(service.with_source_maintenance(Some(Arc::new(backend.clone()))));
    fixture.operator = operator;
}

async fn workflow(
    fixture: &Fixture,
    caller: &Credentials,
    method: &'static str,
    args: Value,
) -> Result<Receipt, ReadError> {
    let service = &fixture.service;
    let access = &caller.access_token;
    let admission = service.mint(access, Audience::Agent).await.unwrap();
    let id = admission.command_id.to_string();
    service
        .write_workflow(
            access,
            PROJECT,
            method,
            &args,
            (mutation(&admission, &id), None),
        )
        .await
}

fn mutation<'a>(admission: &'a Admission, command: &'a str) -> Mutation<'a> {
    Mutation {
        command_id: command,
        admission: Some(admission.proof()),
        signature: None,
    }
}

fn success(result: Result<Receipt, ReadError>) -> Value {
    match result {
        Ok(Receipt {
            outcome: ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(body))),
            ..
        })
        | Ok(Receipt {
            outcome:
                ReceiptOutcome::Operation(Operation {
                    state: OperationState::Succeeded(ReceiptBody::Inline(body)),
                    ..
                }),
            ..
        }) => body,
        Ok(Receipt {
            outcome: ReceiptOutcome::Terminal(Terminal::Failure { code, .. }),
            ..
        })
        | Ok(Receipt {
            outcome:
                ReceiptOutcome::Operation(Operation {
                    state: OperationState::Failed(Terminal::Failure { code, .. }),
                    ..
                }),
            ..
        }) => panic!("command failed: {code}"),
        Err(error) => panic!("command refused: {}", read_code(error)),
        _ => panic!("expected terminal inline response"),
    }
}

fn assert_failure(result: Result<Receipt, ReadError>, expected: &str) {
    let code = match result {
        Err(error) => read_code(error).into(),
        Ok(Receipt {
            outcome: ReceiptOutcome::Terminal(Terminal::Failure { code, .. }),
            ..
        }) => code,
        _ => panic!("expected refused command"),
    };
    assert_eq!(code, expected);
}

fn stale_details(result: Result<Receipt, ReadError>, expected: &str) -> Value {
    let details = match result {
        Err(ReadError::Rule("EVIDENCE_STALE", details)) => details,
        Ok(Receipt {
            outcome:
                ReceiptOutcome::Terminal(Terminal::Failure {
                    code,
                    body: Some(ReceiptBody::Inline(details)),
                }),
            ..
        }) if code == "EVIDENCE_STALE" => details,
        _ => panic!("expected an evidence refusal with details"),
    };
    assert_eq!(details["reason"], expected);
    assert!(details["expected"].is_object());
    assert!(details["actual"].is_object());
    assert!(
        details["next_step"]
            .as_str()
            .is_some_and(|step| !step.is_empty())
    );
    details
}

fn read_code(error: ReadError) -> &'static str {
    match error {
        ReadError::Rule(code, _) => code,
        ReadError::Auth(error) => error.code(),
    }
}

async fn claim_task(fixture: &Fixture, worker: &Credentials, task: &str) -> Value {
    success(
        workflow(
            fixture,
            worker,
            "work_claim",
            json!({"task_id":task,"expected_revision":1}),
        )
        .await,
    )
}

struct RegistrationContext<'a> {
    fixture: &'a Fixture,
    worker: &'a Credentials,
    machine: &'a Credentials,
    key: &'a Key,
    capture: &'a Value,
}

impl RegistrationContext<'_> {
    async fn admission(&self) -> Admission {
        self.fixture
            .service
            .mint(&self.worker.access_token, Audience::Agent)
            .await
            .unwrap()
    }

    fn attest(
        &self,
        admission: &Admission,
        task: &str,
        claim: &Value,
        object: &checklist_object_operations::uploads::Upload,
    ) -> Value {
        self.sign(admission, self.report(task, claim, object))
    }

    fn report(
        &self,
        task: &str,
        claim: &Value,
        object: &checklist_object_operations::uploads::Upload,
    ) -> Value {
        let capture = self.capture;
        json!({
            "task_id":task, "attempt_id":claim["id"], "ticket_revision":claim["task"]["revision"],
            "attempt_revision":claim["revision"], "workspace_id":capture["binding"]["workspace_id"],
            "root_fingerprint":capture["binding"]["root_fingerprint"], "object_id":object.object_id,
            "object_version":object.object_version, "capture":capture["capture"],
        })
    }

    fn sign(&self, admission: &Admission, report: Value) -> Value {
        attested(self.fixture, self.machine, self.key, admission, report)
    }

    async fn register(
        &self,
        origin: &Origin,
        admission: &Admission,
        args: &Value,
    ) -> Result<Receipt, ReadError> {
        register(
            self.fixture,
            self.worker,
            origin,
            args,
            mutation(admission, &admission.command_id.to_string()),
        )
        .await
    }
}
