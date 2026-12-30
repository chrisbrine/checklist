use crate::identity_fixture::{Fixture, Key, PROJECT, native_binding, sign_command};
use checklist_api::native_handoff as api;
use checklist_domain::identity::{
    Audience, BrokerBinding, Digest, MachineApproval, Permission, WorkspaceApproval,
};
use checklist_store_admission::{Receipt, ReceiptBody, ReceiptOutcome, Terminal};
use checklist_store_core::{AuthError, Error};
use checklist_store_identity::Credentials;
use checklist_store_native_service::desktop_observations::{DesktopProvider, Target};
use checklist_store_projects::{Read, ResourceView};
use checklist_store_runtime::identity::Mutation;
use checklist_store_runtime::native_handoff::{ATTACH, PREPARE, START};
use serde_json::{Value, json};
use uuid::Uuid;

pub(super) const TASK: &str = "handoff-fixture-task";

pub(super) struct Case {
    pub(super) db: Fixture,
    pub(super) key: Key,
    pub(super) machine: Credentials,
    pub(super) binding: BrokerBinding,
    other_workspace: BrokerBinding,
    pub(super) starter: Credentials,
    starter_target: Target,
}

impl Case {
    pub(super) async fn new(scope: &str) -> Self {
        Self::with_reporter(scope, true).await
    }

    pub(super) async fn with_reporter(scope: &str, reporter: bool) -> Self {
        let db = Fixture::new().await;
        seed_ticket(&db).await;
        let (binding, other_workspace, approval) = approved_bindings(scope, reporter);
        let key = Key::new();
        let machine = db
            .enroll_approved_machine("fixture-handoff-machine", &key, approval)
            .await;
        let starter = db.agent(&key, &machine, &binding).await;
        let starter_target = target_for(&binding, &starter);
        Self {
            db,
            key,
            machine,
            binding,
            other_workspace,
            starter,
            starter_target,
        }
    }

    pub(super) async fn enroll(&self, conversation: Uuid) -> (Credentials, Target) {
        self.enroll_in(&self.binding, conversation).await
    }

    async fn enroll_in(
        &self,
        workspace: &BrokerBinding,
        conversation: Uuid,
    ) -> (Credentials, Target) {
        let mut binding = workspace.clone();
        binding.conversation = conversation.to_string();
        let credentials = self.db.agent(&self.key, &self.machine, &binding).await;
        let target = target_for(&binding, &credentials);
        (credentials, target)
    }

    pub(super) async fn worker(
        &self,
        agent: &Credentials,
        method: &str,
        args: Value,
    ) -> Result<Receipt, AuthError> {
        let admission = self
            .db
            .service
            .mint(&agent.access_token, Audience::Agent)
            .await
            .unwrap();
        api::submit(
            &self.db.service,
            &agent.access_token,
            PROJECT,
            method,
            &args,
            Mutation {
                command_id: &admission.command_id.to_string(),
                admission: Some(admission.proof()),
                signature: None,
            },
        )
        .await
    }

    async fn start(&self) -> Value {
        success(
            self.worker(&self.starter, START, json!({"task_id":TASK}))
                .await
                .unwrap(),
        )
    }

    async fn observe(&self, target: &Target, observation: Value) -> Result<Value, AuthError> {
        let body = json!({"target":target,"observation":observation});
        assert!(api::is_observation(&body));
        api::observe(&self.db.service, &self.machine.access_token, body).await
    }

    async fn prepare(&self, attempt: &Value, revision: i64) -> Receipt {
        let args = json!({"task_id":TASK,"expected_revision":revision,"provider":"codex","attempt_id":attempt});
        let signed = sign_command(&self.db, PREPARE, Some(PROJECT), &args).await;
        let receipt = api::submit(
            &self.db.service,
            &self.db.owner.access_token,
            PROJECT,
            PREPARE,
            &args,
            signed.mutation(),
        )
        .await
        .unwrap();
        let original = self
            .db
            .service
            .owner_receipt(
                &self.db.owner.access_token,
                Some(PROJECT),
                &receipt.command_id,
            )
            .await
            .unwrap();
        assert_eq!(receipt, original);
        receipt
    }

    async fn ticket(&self) -> ResourceView {
        self.db
            .service
            .read_project_resource(
                &self.db.owner.access_token,
                Read::Ticket(PROJECT, TASK),
                &json!({}),
            )
            .await
            .unwrap()
    }

    async fn unchanged_authority(&self, revision: i64) {
        let authority: (i64, bool, Option<String>, Option<String>, i64) = sqlx::query_as(
            "SELECT revision::bigint,assigned_owner,assigned_session_id::text,active_attempt_id::text,
                 (SELECT count(*) FROM checklist.attempts WHERE project_id=$1 AND task_id=$2)
             FROM checklist.tickets WHERE project_id=$1 AND id=$2",
        )
        .bind(PROJECT).bind(TASK).fetch_one(&self.db.pool).await.unwrap();
        assert_eq!(authority, (revision, true, None, None, 0));
    }

    async fn preassign_owner(&self) {
        sqlx::query(
            "UPDATE checklist.tickets SET assigned_owner=true WHERE project_id=$1 AND id=$2",
        )
        .bind(PROJECT)
        .bind(TASK)
        .execute(&self.db.pool)
        .await
        .unwrap();
    }

    async fn event_count(&self, kind: &str) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM checklist.events WHERE project_id=$1 AND entity_id=$2 AND kind=$3")
            .bind(PROJECT).bind(TASK).bind(kind).fetch_one(&self.db.pool).await.unwrap()
    }
}

fn target_for(binding: &BrokerBinding, credentials: &Credentials) -> Target {
    Target {
        project_id: PROJECT.into(),
        session_id: credentials.issuer_id.clone(),
        recipient_generation: credentials.issuer_generation.parse().unwrap(),
        installation: binding.native_installation.clone(),
        conversation: binding.conversation.parse().unwrap(),
        provider: DesktopProvider::Codex,
    }
}

pub(super) fn success(receipt: Receipt) -> Value {
    let ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(data))) = receipt.outcome
    else {
        panic!("expected an inline success, got {:?}", receipt.outcome);
    };
    data
}

pub(super) fn rejected(receipt: Receipt, expected: &str) {
    assert!(
        matches!(&receipt.outcome, ReceiptOutcome::Terminal(Terminal::Failure {code,..}) if code == expected),
        "expected {expected}, got {:?}",
        receipt.outcome
    );
}

fn start_result(attempt: &Value, outcome: Value) -> Value {
    json!({"kind":"codex_handoff_start","task_id":TASK,"attempt_id":attempt,"outcome":outcome})
}

async fn seed_ticket(db: &Fixture) {
    db.store.prepare_event_window().await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.epics(project_id,id,key,revision,name)
                 VALUES ($1,'handoff-epic','ID-E1',1,'Fixture')",
    )
    .bind(PROJECT)
    .execute(&db.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
                 VALUES ($1,'handoff-queued',1,'Queued','queued',1),
                        ($1,'handoff-done',1,'Done','done',2)",
    )
    .bind(PROJECT)
    .execute(&db.pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness)
                 VALUES ($1,$2,'ID-1',1,'handoff-epic','handoff-queued','Fixture ticket','ready')")
        .bind(PROJECT).bind(TASK).execute(&db.pool).await.unwrap();
}

fn approved_bindings(
    scope: &str,
    reporter: bool,
) -> (BrokerBinding, BrokerBinding, MachineApproval) {
    let mut binding = native_binding();
    binding.binding_scope = scope.into();
    binding.conversation = Uuid::new_v4().to_string();
    binding.capabilities = [START, ATTACH, "session_inbox", "task_get"]
        .map(str::to_owned)
        .into();
    let approved_workspace = |binding: &BrokerBinding| WorkspaceApproval {
        id: binding.workspace_id.clone(),
        project_id: PROJECT.into(),
        root_ref: binding.root_ref.clone(),
        root_fingerprint: binding.root_fingerprint,
        binding_scope: binding.binding_scope.clone(),
        permission: Permission::Write,
        capabilities: binding.capabilities.clone(),
    };
    let mut other_workspace = binding.clone();
    other_workspace.workspace_id = "other-handoff-workspace".into();
    other_workspace.root_ref = "other-handoff-root".into();
    other_workspace.root_fingerprint = Digest::hash(b"other-handoff-root");
    other_workspace.binding_scope = "codex_desktop".into();
    let mut starter_workspace = approved_workspace(&binding);
    if scope == "codex_desktop" {
        starter_workspace
            .capabilities
            .insert("codex_handoff_report".into());
    }
    if reporter && scope == "codex_desktop" {
        binding.capabilities.insert("codex_handoff_report".into());
    }
    let mut approval =
        crate::identity_fixture::approve_bound_workspace(&binding, Permission::Write);
    approval.workspaces = vec![starter_workspace, approved_workspace(&other_workspace)];
    (binding, other_workspace, approval)
}

#[checklist_test_pg::pg_test]
async fn enrolled_desktop_root_without_reporter_never_prepares_a_native_start() {
    let case = Case::with_reporter("codex_desktop", false).await;
    for _ in 0..2 {
        let result = case.start().await;
        assert_eq!(result["state"], "unavailable");
        assert_eq!(result["fallback"]["owner_send_required"], true);
        assert!(result.get("host_request").is_none());
    }
    assert_eq!(case.event_count("codex_thread_prepared").await, 0);
    let prepared: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.workflow_records
         WHERE project_id=$1 AND task_id=$2 AND family='codex_handoff_attempt' AND state='prepared'",
    )
    .bind(PROJECT)
    .bind(TASK)
    .fetch_one(&case.db.pool)
    .await
    .unwrap();
    assert_eq!(prepared, 0);
}

#[checklist_test_pg::pg_test]
async fn owner_send_from_another_approved_workspace_does_not_settle() {
    let case = Case::new("codex_desktop").await;
    let pending = case.start().await;
    let attempt = &pending["attempt_id"];
    case.observe(
        &case.starter_target,
        start_result(attempt, json!({"state":"refused"})),
    )
    .await
    .unwrap();
    let preparation = case.prepare(attempt, 1).await;
    let observation = json!({"kind":"codex_handoff_owner_send","task_id":TASK,"preparation_id":preparation.command_id});
    success(preparation);
    let (_, other) = case.enroll_in(&case.other_workspace, Uuid::new_v4()).await;
    let before = case.ticket().await;
    assert!(matches!(
        case.observe(&other, observation.clone()).await,
        Err(AuthError::Store(Error::Unauthorized))
    ));
    assert_eq!(case.ticket().await.etag, before.etag);
    assert!(case.ticket().await.data["codex_handoff"]["owner_send_receipt"].is_null());
    assert_eq!(case.event_count("codex_owner_send_observed").await, 0);

    let (_, intended) = case.enroll(Uuid::new_v4()).await;
    let sent = case.observe(&intended, observation).await.unwrap();
    assert_eq!(sent["thread_id"], json!(intended.conversation));
}

#[checklist_test_pg::pg_test]
async fn owner_send_at_a_new_workspace_revision_needs_a_new_preparation() {
    let case = Case::new("codex_cli").await;
    let result = case.start().await;
    let attempt = &result["attempt_id"];
    let first = case.prepare(attempt, 1).await;
    let first_id = first.command_id.clone();
    success(first);

    sqlx::query("UPDATE checklist.workspace_grants SET revision=revision+1 WHERE id=$1")
        .bind(&case.other_workspace.workspace_id)
        .execute(&case.db.pool)
        .await
        .unwrap();
    let (_, current) = case.enroll_in(&case.other_workspace, Uuid::new_v4()).await;
    assert!(matches!(
        case.observe(&current, owner_send_observation(&first_id))
            .await,
        Err(AuthError::Store(Error::Unauthorized))
    ));
    assert_eq!(case.event_count("codex_owner_send_observed").await, 0);
    let next = case.prepare(attempt, 1).await;
    let next_id = next.command_id.clone();
    success(next);
    let sent = case
        .observe(&current, owner_send_observation(&next_id))
        .await
        .unwrap();
    assert_eq!(sent["thread_id"], json!(current.conversation));
}

#[checklist_test_pg::pg_test]
async fn host_result_and_exact_attested_self_attachment_are_separate() {
    let case = Case::new("codex_desktop").await;
    case.preassign_owner().await;
    for name in [START, ATTACH] {
        assert!(
            case.db
                .service
                .agent_has_action(&case.starter.access_token, api::agent_action(name).unwrap(),)
                .await
                .unwrap()
        );
    }
    let pending = case.start().await;
    assert_eq!(pending["started"], false);
    assert_eq!(pending["state"], "prepared");
    assert!(pending.get("thread_id").is_none());
    assert_eq!(pending["host_request"]["tool"], "codex_app.create_thread");
    let prompt = pending["host_request"]["prompt"].as_str().unwrap();
    assert!(prompt.contains(&json!({"project_id":PROJECT,"task_id":TASK}).to_string()));
    assert!(prompt.contains(pending["attempt_id"].as_str().unwrap()));
    rejected(
        case.worker(&case.starter, START, json!({"task_id":TASK}))
            .await
            .unwrap(),
        "CODEX_HANDOFF_PENDING",
    );

    let attached = assert_only_reporter_commits_start(&case, &pending).await;
    assert_exact_self_attachment(&case, &attached).await;
}

async fn assert_only_reporter_commits_start(case: &Case, pending: &Value) -> Credentials {
    let thread = Uuid::new_v4();
    let attempt = &pending["attempt_id"];
    let observation = start_result(attempt, json!({"state":"created","thread_id":thread}));
    assert_forged_start_refused(case, attempt, thread, &observation).await;
    let (attached, attached_target) = case.enroll(thread).await;
    let wrong_source = case.observe(&attached_target, observation.clone()).await;
    assert!(matches!(
        wrong_source,
        Err(AuthError::Store(Error::Unauthorized))
    ));

    assert_exact_start_observation(case, thread, observation).await;
    attached
}

async fn assert_forged_start_refused(
    case: &Case,
    attempt: &Value,
    thread: Uuid,
    observation: &Value,
) {
    let forged = case
        .worker(
            &case.starter,
            START,
            json!({"task_id":TASK,"thread_id":thread}),
        )
        .await;
    assert!(matches!(forged, Err(AuthError::Store(Error::InvalidInput))));
    let posted = api::observe(
        &case.db.service,
        &case.starter.access_token,
        json!({"target":case.starter_target,"observation":observation}),
    )
    .await;
    assert!(matches!(posted, Err(AuthError::Store(Error::Unauthorized))));
    let caller_as_result = case
        .observe(
            &case.starter_target,
            start_result(
                attempt,
                json!({"state":"created","thread_id":case.starter_target.conversation}),
            ),
        )
        .await;
    assert!(matches!(
        caller_as_result,
        Err(AuthError::Store(Error::InvalidInput))
    ));
}

async fn assert_exact_start_observation(case: &Case, thread: Uuid, observation: Value) {
    let committed = case
        .observe(&case.starter_target, observation.clone())
        .await
        .unwrap();
    assert_eq!(committed["thread_id"], json!(thread));
    assert_eq!(committed["state"], "host_created");
    assert_eq!(committed["attachment_state"], "pending_self_attach");
    assert_eq!(committed["started"], true);
    assert_eq!(
        case.observe(&case.starter_target, observation)
            .await
            .unwrap(),
        committed
    );
    assert!(case.ticket().await.data.get("codex_handoff").is_none());
    assert_eq!(case.event_count("codex_thread_requested").await, 1);
    assert_eq!(case.event_count("session_context_attached").await, 0);
}

async fn assert_exact_self_attachment(case: &Case, attached: &Credentials) {
    let forged = case
        .worker(
            &case.starter,
            ATTACH,
            json!({"task_id":TASK,"session_id":attached.issuer_id}),
        )
        .await;
    assert!(matches!(forged, Err(AuthError::Store(Error::InvalidInput))));
    assert_attachment_replay(case, attached).await;
    case.unchanged_authority(1).await;
}

async fn assert_attachment_replay(case: &Case, attached: &Credentials) {
    let link = success(
        case.worker(attached, ATTACH, json!({"task_id":TASK}))
            .await
            .unwrap(),
    );
    assert_eq!(link["session_id"], attached.issuer_id);
    assert_eq!(link["current_state"], "linked");
    assert_eq!(link["task_id"], TASK);
    assert_eq!(link["project_id"], PROJECT);
    assert_eq!(link["claim_acquired"], false);
    assert_eq!(link["assignment_changed"], false);
    assert_eq!(
        success(
            case.worker(attached, ATTACH, json!({"task_id":TASK}))
                .await
                .unwrap()
        ),
        link
    );
    assert_eq!(case.event_count("session_context_attached").await, 1);
}

#[checklist_test_pg::pg_test]
async fn the_three_confirmed_failures_offer_the_app_fallback() {
    let case = Case::new("codex_desktop").await;
    case.preassign_owner().await;
    let mut previous = None;
    for state in ["unavailable", "refused", "failed"] {
        let pending = case.start().await;
        let attempt = &pending["attempt_id"];
        if let Some(previous) = &previous {
            rejected(case.prepare(previous, 1).await, "CODEX_HANDOFF_CHANGED");
        }
        let fake = case
            .observe(
                &case.starter_target,
                start_result(attempt, json!({"state":state,"thread_id":Uuid::new_v4()})),
            )
            .await;
        assert!(matches!(fake, Err(AuthError::Store(Error::InvalidInput))));
        let result = case
            .observe(
                &case.starter_target,
                start_result(attempt, json!({"state":state})),
            )
            .await
            .unwrap();
        assert_eq!(result["state"], state);
        assert_eq!(result["started"], false);
        assert_eq!(result["fallback"]["owner_send_required"], true);
        assert!(result.get("thread_id").is_none());
        let before = case.ticket().await;
        assert_eq!(
            before.data["codex_handoff"],
            json!({
                "state":state,"attempt_id":attempt,"owner_send_receipt":null,
            })
        );
        let prepared = success(case.prepare(attempt, 1).await);
        assert_eq!(
            prepared,
            json!({
                "project_id":PROJECT,"task_id":TASK,"revision":1,"key":"ID-1","provider":"codex",
                "attempt_id":attempt,"started":false,"owner_send_required":true,
                "claim_acquired":false,"assignment_changed":false,
            })
        );
        assert_eq!(case.ticket().await.etag, before.etag);
        assert_eq!(case.event_count("codex_owner_send_observed").await, 0);
        previous = Some(attempt.clone());
    }
    case.unchanged_authority(1).await;
}

#[checklist_test_pg::pg_test]
async fn owner_send_requires_native_observation_and_current_preparation() {
    let case = Case::new("codex_desktop").await;
    case.preassign_owner().await;
    let pending = case.start().await;
    let attempt = &pending["attempt_id"];
    case.observe(
        &case.starter_target,
        start_result(attempt, json!({"state":"refused"})),
    )
    .await
    .unwrap();
    let stale = case.prepare(attempt, 1).await.command_id;
    sqlx::query("UPDATE checklist.tickets SET revision=2 WHERE project_id=$1 AND id=$2")
        .bind(PROJECT)
        .bind(TASK)
        .execute(&case.db.pool)
        .await
        .unwrap();
    let receipt = case.prepare(attempt, 2).await;
    let prepare_id = receipt.command_id.clone();
    success(receipt);
    let (agent, target) = case.enroll(Uuid::new_v4()).await;
    let link = success(
        case.worker(&agent, ATTACH, json!({"task_id":TASK}))
            .await
            .unwrap(),
    );
    assert_eq!(link["session_id"], agent.issuer_id);
    let before = case.ticket().await;
    assert!(before.data["codex_handoff"]["owner_send_receipt"].is_null());
    assert_untrusted_owner_send_refused(&case, attempt, &target, &stale, &prepare_id).await;
    let sent = case
        .observe(&target, owner_send_observation(&prepare_id))
        .await
        .unwrap();
    assert_eq!(sent["state"], "sent");
    assert_eq!(sent["preparation_id"], prepare_id);
    assert_ne!(sent["receipt_id"], prepare_id);
    assert_eq!(sent["thread_id"], json!(target.conversation));
    assert_eq!(
        case.observe(&target, owner_send_observation(&prepare_id))
            .await
            .unwrap(),
        sent
    );
    let after = case.ticket().await;
    assert_ne!(before.etag, after.etag);
    assert_eq!(before.data["revision"], after.data["revision"]);
    assert_eq!(after.data["codex_handoff"]["owner_send_receipt"], sent);
    assert_eq!(case.event_count("codex_owner_send_observed").await, 1);
    rejected(case.prepare(attempt, 2).await, "CODEX_HANDOFF_CHANGED");
    case.unchanged_authority(2).await;
}

fn owner_send_observation(id: &str) -> Value {
    json!({"kind":"codex_handoff_owner_send","task_id":TASK,"preparation_id":id})
}

async fn assert_untrusted_owner_send_refused(
    case: &Case,
    attempt: &Value,
    target: &Target,
    stale: &str,
    prepare_id: &str,
) {
    assert!(matches!(
        case.observe(target, owner_send_observation(stale)).await,
        Err(AuthError::Store(Error::Conflict))
    ));
    let unsigned = case
        .db
        .service
        .mint(&case.db.owner.access_token, Audience::Owner)
        .await
        .unwrap();
    let unsigned = api::submit(
        &case.db.service,
        &case.db.owner.access_token,
        PROJECT,
        PREPARE,
        &json!({"task_id":TASK,"expected_revision":2,"provider":"codex","attempt_id":attempt}),
        Mutation {
            command_id: &unsigned.command_id.to_string(),
            admission: Some(unsigned.proof()),
            signature: None,
        },
    )
    .await;
    assert!(matches!(
        unsigned,
        Err(AuthError::Store(
            Error::Unauthorized | Error::OwnerProofRefused
        ))
    ));
    let forged = api::observe(
        &case.db.service,
        &case.db.owner.access_token,
        json!({"target":target,"observation":owner_send_observation(prepare_id)}),
    )
    .await;
    assert!(matches!(forged, Err(AuthError::Store(Error::Unauthorized))));
    assert_eq!(case.event_count("codex_owner_send_observed").await, 0);
}

#[checklist_test_pg::pg_test]
async fn unenrolled_host_has_no_start_effect_and_a_closed_ticket_refuses_attachment() {
    let case = Case::new("codex_cli").await;
    case.preassign_owner().await;
    let result = case.start().await;
    assert_eq!(result["state"], "unavailable");
    assert_eq!(result["started"], false);
    assert!(result.get("host_request").is_none());
    assert_eq!(
        case.ticket().await.data["codex_handoff"]["state"],
        "unavailable"
    );
    sqlx::query("UPDATE checklist.tickets SET status_id='handoff-done',revision=2 WHERE project_id=$1 AND id=$2")
        .bind(PROJECT).bind(TASK).execute(&case.db.pool).await.unwrap();
    assert!(case.ticket().await.data.get("codex_handoff").is_none());
    rejected(
        case.prepare(&result["attempt_id"], 2).await,
        "INVALID_TRANSITION",
    );
    rejected(
        case.worker(&case.starter, ATTACH, json!({"task_id":TASK}))
            .await
            .unwrap(),
        "INVALID_TRANSITION",
    );
    case.unchanged_authority(2).await;
}
