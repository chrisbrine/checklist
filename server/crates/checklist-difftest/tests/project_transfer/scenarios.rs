use crate::identity_fixture::{
    Fixture, OTHER_PROJECT, OWNER_ID, OWNER_PRINCIPAL, PROJECT, Signed, sign_command,
};
use checklist_api::project_transfer as api;
use checklist_domain::project_transfer::{Method, Stage};
use checklist_store_admission::queues::WorkerLane;
use checklist_store_admission::{
    Access, Authorize, Caller, IssuerKind, OperationRun, OperationState, Receipt, ReceiptBody,
    ReceiptOutcome, Scope, Terminal,
};
use checklist_store_core::Error;
use checklist_store_project_transfer::history::retire_for_purged_ticket;
use checklist_store_project_transfer::service::{Input, StageReader};
use checklist_store_runtime::project_transfer::ProjectTransfer;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::sync::Mutex;
use uuid::Uuid;

const SOURCE: &[u8] = include_bytes!("../../fixtures/3Hc/project.json");

const CALLER: Caller<'static> = Caller::Issuer {
    principal: OWNER_PRINCIPAL,
    id: OWNER_ID,
    kind: IssuerKind::OwnerDevice,
    generation: 1,
    authority_epoch: 1,
};
const SCOPE: Scope<'static> = Scope::Project {
    id: PROJECT,
    grant_generation: 1,
};

struct OwnerRunner;
impl Authorize for OwnerRunner {
    async fn authorize(
        &self,
        _: &mut PgConnection,
        caller: Caller<'_>,
        scope: Scope<'_>,
        _: Access<'_>,
    ) -> Result<(), Error> {
        assert_eq!(caller.principal(), OWNER_PRINCIPAL);
        assert_eq!(scope.project(), Some(PROJECT));
        Ok(())
    }
}

#[derive(Default)]
struct Stages(Mutex<Option<Vec<u8>>>);

impl Stages {
    fn set(&self, bytes: Option<Vec<u8>>) {
        *self.0.lock().unwrap() = bytes;
    }
}

impl StageReader for Stages {
    async fn load(
        &self,
        caller: Caller<'_>,
        scope: Scope<'_>,
        upload: &str,
    ) -> Result<Stage, Error> {
        assert_eq!(caller.principal(), OWNER_PRINCIPAL);
        assert_eq!(scope.project(), Some(PROJECT));
        assert!(matches!(
            scope,
            Scope::Project {
                grant_generation: 1,
                ..
            }
        ));
        assert_eq!(upload, "stage-fixture");
        let document = self.0.lock().unwrap().clone().ok_or(Error::NotFound)?;
        Ok(Stage {
            document,
            files: Vec::new(),
        })
    }
}

struct Case {
    fixture: Fixture,
    service: ProjectTransfer,
    stages: Stages,
}

impl Case {
    async fn new() -> Self {
        let fixture = Fixture::new().await;
        fixture.store.prepare_event_window().await.unwrap();
        for project in [PROJECT, OTHER_PROJECT] {
            sqlx::query("INSERT INTO checklist.project_work_fences(project_id) VALUES($1)")
                .bind(project)
                .execute(&fixture.pool)
                .await
                .unwrap();
        }
        sqlx::query(
            "INSERT INTO checklist.workflow_records (id,project_id,family,revision,details)
                     VALUES ('foreign-fixture-marker',$1,'task_alias',1,'{}')",
        )
        .bind(OTHER_PROJECT)
        .execute(&fixture.pool)
        .await
        .unwrap();
        let service = ProjectTransfer::new(fixture.store.clone(), fixture.service.clone());
        let stages = Stages::default();
        stages.set(Some(SOURCE.to_vec()));
        Self {
            fixture,
            service,
            stages,
        }
    }

    async fn submit(&self, method: Method, args: &Value, signed: &Signed) -> Receipt {
        api::submit(
            &self.service,
            &self.fixture.owner.access_token,
            PROJECT,
            method,
            args,
            signed.mutation(),
        )
        .await
        .unwrap()
    }

    async fn finish(&self, method: Method, signed: &Signed, receipt: Receipt) -> Receipt {
        let ReceiptOutcome::Operation(operation) = receipt.outcome else {
            panic!("expected operation");
        };
        assert_eq!(operation.state, OperationState::Queued);
        let lane = WorkerLane {
            kind: "operation",
            machine_id: None,
            owner: Uuid::new_v4(),
        };
        let mut leases = self.fixture.store.claim_jobs(&lane, 1).await.unwrap();
        let lease = leases.pop().unwrap();
        assert_eq!(lease.target_id, operation.id.to_string());
        let run: OperationRun = self
            .fixture
            .store
            .start_operation(CALLER, SCOPE, operation.id, &lease, &OwnerRunner)
            .await
            .unwrap();
        self.service
            .finish(
                Input {
                    method,
                    caller: CALLER,
                    scope: SCOPE,
                    run: &run,
                    lease: &lease,
                },
                &OwnerRunner,
                &self.stages,
            )
            .await
            .unwrap_or_else(|error| {
                panic!(
                    "{} operation failed at store boundary: {error:?}",
                    method.name()
                )
            });
        self.fixture
            .service
            .owner_receipt(
                &self.fixture.owner.access_token,
                Some(PROJECT),
                signed.mutation().command_id,
            )
            .await
            .unwrap()
    }

    async fn command(&self, method: Method, args: &Value) -> Receipt {
        let signed = sign_command(&self.fixture, method.name(), Some(PROJECT), args).await;
        let receipt = self.submit(method, args, &signed).await;
        self.finish(method, &signed, receipt).await
    }

    async fn successful(&self, method: Method, args: &Value) -> Value {
        let value = self.command(method, args).await;
        self.inline(&value).await
    }

    async fn inline(&self, receipt: &Receipt) -> Value {
        let ReceiptOutcome::Operation(operation) = &receipt.outcome else {
            panic!("expected operation");
        };
        match &operation.state {
            OperationState::Succeeded(ReceiptBody::Inline(value)) => value.clone(),
            OperationState::Succeeded(ReceiptBody::Payload(id)) => {
                let parts: Vec<Vec<u8>> = sqlx::query_scalar(
                    "SELECT data FROM checklist.payload_parts WHERE payload_id=$1 ORDER BY ordinal",
                )
                .bind(id)
                .fetch_all(&self.fixture.pool)
                .await
                .unwrap();
                serde_json::from_slice(&parts.concat()).unwrap()
            }
            state => panic!("expected success, got {state:?}"),
        }
    }

    async fn receipt(
        &self,
        id: &Value,
        project: &str,
    ) -> Result<Value, checklist_store_core::AuthError> {
        api::receipt(
            &self.service,
            &self.fixture.owner.access_token,
            project,
            &json!({"receipt_id":id}),
        )
        .await
    }

    async fn tickets(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM checklist.tickets WHERE project_id=$1")
            .bind(PROJECT)
            .fetch_one(&self.fixture.pool)
            .await
            .unwrap()
    }

    async fn change_destination(&self, id: &str) {
        // A scoped record can change without incrementing the project's revision.
        sqlx::query(
            "INSERT INTO checklist.workflow_records (id,project_id,family,revision,details)
                     VALUES ($1,$2,'test_note',1,'{}')",
        )
        .bind(id)
        .bind(PROJECT)
        .execute(&self.fixture.pool)
        .await
        .unwrap();
    }
}

fn failure(receipt: Receipt) -> String {
    let ReceiptOutcome::Operation(operation) = receipt.outcome else {
        panic!("expected operation");
    };
    let OperationState::Failed(Terminal::Failure { code, .. }) = operation.state else {
        panic!("expected refusal, got {:?}", operation.state);
    };
    code
}

fn args(namespace: &str) -> Value {
    json!({"staged_upload":"stage-fixture","source_format":"checklist-project/1","source_namespace":namespace})
}

fn commit(mut args: Value, preview: &Value) -> Value {
    args["expected_revision"] = preview["destination_revision"].clone();
    args["preview_digest"] = preview["preview_digest"].clone();
    args
}

fn has(doc: &Value, key: &str, value: &Value) -> bool {
    match doc {
        Value::Object(fields) => {
            fields.get(key) == Some(value) || fields.values().any(|child| has(child, key, value))
        }
        Value::Array(items) => items.iter().any(|child| has(child, key, value)),
        _ => false,
    }
}

pub(super) async fn run() -> Value {
    let c = Case::new().await;
    assert!(api::decode_arguments(br#"{"staged_upload":"one","staged_upload":"two"}"#).is_err());

    let request = args("synthetic-source");
    let (review, changed) = check_preview_fences(&c, &request).await;
    let (idempotency, id, command) = check_idempotent_import(&c, &request, changed).await;
    let (history, receipt) = check_historical_export(&c, &id).await;
    let (rollback, second) = check_rollback(&c, &id, &command, &receipt).await;
    check_purged_history(&c, &second["receipt_id"]).await;

    json!({"review":review,"idempotency":idempotency,"history":history,"rollback":rollback})
}

async fn check_preview_fences(c: &Case, request: &Value) -> (Value, Value) {
    let preview = c.successful(Method::Preview, request).await;
    let mut changed: Value = serde_json::from_slice(SOURCE).unwrap();
    changed["project"]["brief"] = json!("Changed source after preview");
    c.stages.set(Some(serde_json::to_vec(&changed).unwrap()));
    let changed_source = failure(
        c.command(Method::Commit, &commit(request.clone(), &preview))
            .await,
    );
    changed["task"]
        .as_array_mut()
        .unwrap()
        .push(preview["canonical_bundle"]["source_envelope"]["task"][0].clone());
    c.stages.set(Some(serde_json::to_vec(&changed).unwrap()));
    let duplicate = c.successful(Method::Preview, request).await;
    assert_eq!(
        failure(
            c.command(Method::Commit, &commit(request.clone(), &duplicate))
                .await
        ),
        "IMPORT_MAPPING_REQUIRED"
    );
    assert_eq!(c.tickets().await, 0);
    c.stages.set(Some(SOURCE.to_vec()));
    c.change_destination("edit-before-commit").await;
    let changed_destination = failure(
        c.command(Method::Commit, &commit(request.clone(), &preview))
            .await,
    );
    let review = json!({
        "authority":preview["authority"],"task_count":preview["counts"]["task"],
        "source_reconciliation":has(&preview["diagnostics"],"code",&json!("historical_work_requires_reconciliation")),
        "missing_file":has(&preview["files"],"availability",&json!("unavailable_or_pruned")),
        "duplicate_blocked":duplicate["blockers"].as_array().is_some_and(|rows|rows.iter().any(|row|
            row.as_str().is_some_and(|value|value.starts_with("duplicate_source_identity:task:")))),
        "stale_source_refused":changed_source=="IMPORT_PREVIEW_CHANGED",
        "stale_destination_refused":changed_destination=="IMPORT_PREVIEW_CHANGED",
    });
    (review, changed)
}

async fn check_idempotent_import(
    c: &Case,
    request: &Value,
    mut changed: Value,
) -> (Value, Value, Value) {
    let preview = c.successful(Method::Preview, request).await;
    let command = commit(request.clone(), &preview);
    let signed = sign_command(&c.fixture, Method::Commit.name(), Some(PROJECT), &command).await;
    let accepted = c.submit(Method::Commit, &command, &signed).await;
    let finished = c.finish(Method::Commit, &signed, accepted).await;
    let result = c.inline(&finished).await;
    let id = result["receipt_id"].clone();
    c.stages.set(None);
    let replay = c.submit(Method::Commit, &command, &signed).await;
    c.stages.set(Some(SOURCE.to_vec()));
    let source_replay = c.successful(Method::Commit, &command).await;
    changed["task"].as_array_mut().unwrap().pop();
    c.stages.set(Some(serde_json::to_vec(&changed).unwrap()));
    let changed_namespace = failure(c.command(Method::Commit, &command).await);
    c.stages.set(Some(SOURCE.to_vec()));
    let idempotency = json!({
        "original_command_replayed":replay==finished,
        "source_replayed":source_replay["source_replayed"]==true && source_replay["receipt_id"]==id,
        "changed_namespace_refused":changed_namespace=="IMPORT_SOURCE_CONFLICT",
        "one_ticket":c.tickets().await==1,
    });

    (idempotency, id, command)
}

async fn check_historical_export(c: &Case, id: &Value) -> (Value, Value) {
    let receipt = c.receipt(id, PROJECT).await.unwrap();
    assert_eq!(
        c.receipt(id, OTHER_PROJECT).await.unwrap_err().code(),
        "NOT_FOUND"
    );
    let export = c.successful(Method::Export, &json!({})).await;
    let raw_export = serde_json::to_string(&export).unwrap();
    let local_policy: String =
        sqlx::query_scalar("SELECT agent_rule_changes FROM checklist.projects WHERE id=$1")
            .bind(PROJECT)
            .fetch_one(&c.fixture.pool)
            .await
            .unwrap();
    let inactive: bool = sqlx::query_scalar(
        "SELECT NOT EXISTS(SELECT FROM checklist.attempts WHERE project_id=$1)
           AND NOT EXISTS(SELECT FROM checklist.tickets WHERE project_id=$1 AND (active_attempt_id IS NOT NULL OR assigned_session_id IS NOT NULL))
           AND NOT EXISTS(SELECT FROM checklist.triage_orchestrations WHERE project_id=$1)
           AND NOT EXISTS(SELECT FROM checklist.backup_retention_confirmations WHERE project_id=$1)
           AND NOT EXISTS(SELECT FROM checklist.request_responses WHERE project_id=$1)
           AND NOT EXISTS(SELECT FROM checklist.issuer_keys WHERE issuer_id='source-issuer')
           AND NOT EXISTS(SELECT FROM checklist.auth_tokens WHERE issuer_id='source-issuer')
           AND NOT EXISTS(SELECT FROM checklist.project_grants WHERE issuer_id='source-issuer')
           AND NOT EXISTS(SELECT FROM checklist.sessions WHERE id='source-issuer')
           AND NOT EXISTS(SELECT FROM checklist.owner_proofs WHERE challenge_id='11111111-1111-4111-8111-111111111111')"
    ).bind(PROJECT).fetch_one(&c.fixture.pool).await.unwrap();
    let history = json!({
        "owner_attribution":has(&receipt,"actor",&json!("original-owner")) && has(&receipt,"origin",&json!("human_ui")),
        "distinct_event_identities":has(&receipt["records"],"source_id",&json!("source-event-1"))
            && has(&receipt["records"],"source_id",&json!("source-event-2")),
        "reexport_has_history":has(&export["import_record"],"actor",&json!("original-owner"))
            && has(&export["import_record"],"id",&json!("source-key"))
            && !raw_export.contains("foreign-fixture-marker"),
        "reexport_strips_capabilities":(["synthetic-claim-marker","synthetic-access-marker","synthetic-route-marker"]
            .iter().all(|marker|!raw_export.contains(marker))),
        "destination_authority_unchanged":local_policy=="owner_only",
        "no_active_claim_or_consent":inactive,
    });

    (history, receipt)
}

async fn check_rollback(c: &Case, id: &Value, command: &Value, receipt: &Value) -> (Value, Value) {
    let rollback_args = json!({"receipt_id":id,"expected_revision":receipt["revision"]});
    let removed = c.successful(Method::Rollback, &rollback_args).await;
    let rolled_back = c.receipt(id, PROJECT).await.unwrap();
    let count_after_rollback = c.tickets().await;
    let reserved_namespace = failure(c.command(Method::Commit, command).await);

    let next = args("another-import");
    let preview = c.successful(Method::Preview, &next).await;
    let second = c.successful(Method::Commit, &commit(next, &preview)).await;
    c.change_destination("edit-after-import").await;
    let later = failure(
        c.command(
            Method::Rollback,
            &json!({"receipt_id":second["receipt_id"],"expected_revision":1}),
        )
        .await,
    );
    let rollback = json!({
        "untouched_removed":removed["preserved_managed_bytes"]==true && count_after_rollback==0,
        "receipt_retained":rolled_back["state"]=="rolled_back" && rolled_back["revision"]==2,
        "namespace_retained":reserved_namespace=="IMPORT_SOURCE_CONFLICT",
        "later_work_refused":later=="IMPORT_ROLLBACK_CHANGED" && c.tickets().await==1,
    });

    (rollback, second)
}

async fn check_purged_history(c: &Case, receipt_id: &Value) {
    let ticket: String =
        sqlx::query_scalar("SELECT id::text FROM checklist.tickets WHERE project_id=$1")
            .bind(PROJECT)
            .fetch_one(&c.fixture.pool)
            .await
            .unwrap();
    // Model the canonical tombstone through the fixture, then check both the
    // read-time guard and the hook available to the assembled purge.
    sqlx::query("UPDATE checklist.tickets SET purged=true WHERE project_id=$1 AND id=$2")
        .bind(PROJECT)
        .bind(&ticket)
        .execute(&c.fixture.pool)
        .await
        .unwrap();
    let retired = c.receipt(receipt_id, PROJECT).await.unwrap();
    assert_eq!(retired["history_state"], "retired");
    assert_eq!(retired["records"], json!([]));
    let export = c.successful(Method::Export, &json!({})).await;
    assert!(!has(&export, "source_id", &json!("source-event-1")));
    let mut tx = c.fixture.pool.begin().await.unwrap();
    retire_for_purged_ticket(&mut tx, PROJECT, &ticket)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let retired = c.receipt(receipt_id, PROJECT).await.unwrap();
    assert_eq!(retired["history_state"], "retired");
    assert_eq!(retired["records"], json!([]));
}

#[path = "scenarios/fidelity.rs"]
mod fidelity;
