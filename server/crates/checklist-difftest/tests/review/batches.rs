//! Frozen-batch cases. The surrounding gate supplies isolated PostgreSQL and
//! native-enrolled synthetic workers; this module never contacts a live store.
use super::scenarios::Case;
use crate::identity_fixture::PROJECT;
use checklist_store_admission::queues::WorkerLane;
use checklist_store_admission::{
    Access, Authorize, Caller, Command, CommandDigest, CommandOutcome, IssuerKind, OperationState,
    ReceiptBody, ReceiptOutcome, RemovalScope, Scope, Terminal, TransactionWork,
};
use checklist_store_core::Error;
use checklist_store_projects::ReadError;
use checklist_store_runtime::authority::Subject;
use checklist_store_runtime::review::batches;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

fn id(value: &Value) -> &str {
    value["id"].as_str().expect("record identity")
}

fn denied(result: Result<Value, ReadError>) -> &'static str {
    match result {
        Err(ReadError::Rule(code, _)) => code,
        other => panic!("expected a semantic refusal: {other:?}"),
    }
}

async fn task_state(case: &Case, task: &Value) -> Value {
    sqlx::query_scalar(
        "SELECT t.details || jsonb_build_object('id',t.id,'revision',t.revision,
         'active_attempt_id',t.active_attempt_id,'current_manifest_id',t.current_manifest_id,
         'status_category',s.category) FROM checklist.tickets t JOIN checklist.statuses s
         ON s.project_id=t.project_id AND s.id=t.status_id WHERE t.id=$1",
    )
    .bind(id(task))
    .fetch_one(&case.fixture.pool)
    .await
    .unwrap()
}

async fn attempt_state(case: &Case, claim: &Value) -> String {
    sqlx::query_scalar("SELECT state FROM checklist.attempts WHERE id=$1")
        .bind(id(claim))
        .fetch_one(&case.fixture.pool)
        .await
        .unwrap()
}

async fn triage_revision(case: &Case, triage: &Value) -> i64 {
    sqlx::query_scalar("SELECT revision::bigint FROM checklist.triages WHERE id=$1")
        .bind(id(triage))
        .fetch_one(&case.fixture.pool)
        .await
        .unwrap()
}

async fn review_selection(case: &Case, task: &Value) -> Value {
    sqlx::query_scalar(
        "SELECT jsonb_build_object('task_id',t.id,'expected_revision',t.revision,
         'review_request_id',q.id,'target_manifest_id',q.manifest_id,'gate',q.gate)
         FROM checklist.tickets t JOIN checklist.review_requests q
         ON q.project_id=t.project_id AND q.task_id=t.id AND q.manifest_id=t.current_manifest_id
         WHERE t.id=$1 AND q.state='queued' ORDER BY q.created_at,q.id LIMIT 1",
    )
    .bind(id(task))
    .fetch_one(&case.fixture.pool)
    .await
    .unwrap()
}

pub(crate) async fn scenario() -> Value {
    let case = Case::new().await;
    let ([first, second, late], batch, frozen, dispatched) = dispatch_frozen_siblings(&case).await;
    let claims = dispatched["claims"].as_array().unwrap();
    let passing = claims
        .iter()
        .find(|claim| claim["task_id"] == first["id"])
        .unwrap();
    let rejected = claims
        .iter()
        .find(|claim| claim["task_id"] == second["id"])
        .unwrap();
    let (incomplete, unchanged, invalid_member, rolled_back) =
        record_review_siblings(&case, &batch, [&first, &second], [passing, rejected]).await;
    let current = case
        .command(1, "batch_get", json!({"batch_id":id(&batch)}))
        .await
        .unwrap();
    let outcomes = current["outcomes"].as_array().unwrap();
    let accepted = outcomes
        .iter()
        .find(|outcome| outcome["task_id"] == first["id"])
        .unwrap();
    let failed = outcomes
        .iter()
        .find(|outcome| outcome["task_id"] == second["id"])
        .unwrap();
    let ended = |claim: &Value| json!({"attempt_id":id(claim),"claim_token":claim["claim_token"],"progress":"Old authority"});
    json!({"frozen_members_unchanged":frozen == current["members"],
        "claims_match_frozen":claims.len() == 2 && claims.iter().all(|claim| claim["task_id"] == first["id"] || claim["task_id"] == second["id"]),
        "late_member_unclaimed":task_state(&case,&late).await["active_attempt_id"].is_null(),
        "incomplete_set":incomplete,"incomplete_unchanged":unchanged,"invalid_member":invalid_member,
        "invalid_member_rollback":rolled_back,"passing_status":case.status(&first).await,
        "failed_status":case.status(&second).await,"late_status":case.status(&late).await,
        "passing_accepted":accepted["accepted"],"passing_completed":accepted["completed"],
        "failed_outcome":failed["state"],
        "passing_old_authority":denied(case.command(1,"work_checkpoint",ended(passing)).await),
        "failed_old_authority":denied(case.command(1,"work_checkpoint",ended(rejected)).await)})
}

pub(crate) async fn reject_notice() {
    let case = Case::new().await;
    let (implementing, reviewing, task) = start_reject_notice_triages(&case).await;
    let batch = prepare_review_batch(&case, &implementing, &[&task]).await;
    let dispatched = claim_prepared_review(&case, &batch, batch["revision"].clone()).await;
    assert_eq!(
        case.membership_id(&task).await.as_deref(),
        Some(id(&reviewing))
    );
    let reject = super::scenarios::verdict(&dispatched["claims"][0], "reject");
    let outcome = case
        .command(
            1,
            "batch_review_record",
            json!({"batch_id":id(&batch),
        "expected_revision":batch["revision"],"members":[reject]}),
        )
        .await
        .unwrap();
    let recorded = &outcome["results"][0];
    assert_eq!(case.status(&task).await, "queued");
    assert_eq!(
        case.membership_id(&task).await.as_deref(),
        Some(id(&implementing))
    );
    assert_eq!(
        case.notice(&task, recorded).await,
        json!({"count":1,"recipients":["orchestrator"],"saved_id_matches":true})
    );
    assert!(recorded["return_notice_message_id"].is_string());
}

/// Additional native Rust case: malformed policy revisions do not consume an
/// otherwise valid preparation, and disposition never rewrites frozen bytes.
pub(crate) async fn disposition_and_policy_retry() {
    let case = Case::new().await;
    let first = case.task("Prepared lifecycle").await;
    let triage = case.triage("Batch lifecycle").await;
    case.membership(&triage, id(&first), "add").await;
    let batch = prepare_implementation_batch(&case, &triage, &[&first]).await;
    assert_eq!(batch["lifecycle"], "prepared");
    assert!(task_state(&case, &first).await["active_attempt_id"].is_null());
    assert_invalid_policy_retries(&case, &batch).await;
    dispatch_release_and_refuse_discard(&case, &batch, &first).await;
    discard_unused_preparation(&case, &first).await;
}

pub(crate) async fn stale_allocation_is_atomic() {
    let case = Case::new().await;
    let ([first, second], batch) = prepare_stale_allocation(&case).await;
    sqlx::query("UPDATE checklist.tickets SET revision=revision+1 WHERE id=$1")
        .bind(id(&second))
        .execute(&case.fixture.pool)
        .await
        .unwrap();
    assert_eq!(
        denied(
            case.command(
                0,
                "batch_claim",
                json!({"batch_id":id(&batch),
        "expected_revision":1,"policy_revision":batch["policy_revision"]})
            )
            .await
        ),
        "REVISION_CONFLICT"
    );
    assert!(task_state(&case, &first).await["active_attempt_id"].is_null());
    assert!(task_state(&case, &second).await["active_attempt_id"].is_null());
    let current = case
        .command(0, "batch_get", json!({"batch_id":id(&batch)}))
        .await
        .unwrap();
    assert_eq!(current["lifecycle"], "prepared");
    assert!(current["dispatch"].is_null());
}

pub(crate) async fn dispatch_replay_rotates_live_tokens() {
    let case = Case::new().await;
    let task = case.task("Replay original frozen claim").await;
    let triage = case.triage("Frozen claim retry").await;
    case.membership(&triage, id(&task), "add").await;
    let batch = prepare_implementation_batch(&case, &triage, &[&task]).await;
    let dispatched = case
        .command(
            0,
            "batch_claim",
            json!({"batch_id":id(&batch),"expected_revision":1,
        "policy_revision":batch["policy_revision"]}),
        )
        .await
        .unwrap();
    let (redacted, replayed) = validate_live_replay(&case, &dispatched).await;
    case.command(0,"batch_release",json!({"batch_id":id(&batch),"reason":"Synthetic replay check finished",
        "members":[{"attempt_id":replayed["claims"][0]["id"],"claim_token":replayed["claims"][0]["claim_token"]}]})).await.unwrap();
    let ended = replay_implementation_claim(&case, &redacted).await;
    assert!(ended["claims"][0].get("claim_token").is_none());
    assert_eq!(ended["claims"][0]["id"], dispatched["claims"][0]["id"]);
    assert!(task_state(&case, &task).await["active_attempt_id"].is_null());
}

pub(crate) async fn paused_stale_review_rolls_back_all_members() {
    let case = Case::new().await;
    let ([first, second], batch, dispatched) = dispatch_paused_batch(&case).await;
    let claims = dispatched["claims"].as_array().unwrap();
    let first_claim = claims
        .iter()
        .find(|claim| claim["task_id"] == first["id"])
        .unwrap();
    let second_claim = claims
        .iter()
        .find(|claim| claim["task_id"] == second["id"])
        .unwrap();
    let args = json!({"batch_id":id(&batch),"expected_revision":1,
        "members":[case.pass_input(first_claim,1).await,case.pass_input(second_claim,1).await]});
    assert_stale_review_writes_nothing(&case, [&first, &second], &args).await;
    assert_eq!(case.status(&first).await, "review");
    assert_eq!(attempt_state(&case, first_claim).await, "active");
    assert_eq!(attempt_state(&case, second_claim).await, "active");
}

#[path = "batch_retry.rs"]
mod batch_retry;
pub(crate) use batch_retry::{bounded_retry_keeps_original_operation, dispatch_review_batch};

async fn prepare_review_batch(case: &Case, triage: &Value, tasks: &[&Value]) -> Value {
    let revision = triage_revision(case, triage).await;
    let mut selection = Vec::with_capacity(tasks.len());
    for task in tasks {
        selection.push(review_selection(case, task).await);
    }
    case.command(
        1,
        "batch_prepare",
        json!({"triage_id":id(triage),"expected_revision":revision,
            "phase":"review","tasks":selection}),
    )
    .await
    .unwrap()
}

async fn claim_prepared_review(case: &Case, batch: &Value, revision: Value) -> Value {
    case.command(
        1,
        "batch_claim",
        json!({"batch_id":id(batch),"expected_revision":revision,
            "policy_revision":batch["policy_revision"]}),
    )
    .await
    .unwrap()
}

async fn dispatch_frozen_siblings(case: &Case) -> ([Value; 3], Value, Value, Value) {
    let first = case.task("Passing sibling").await;
    let second = case.task("Failing sibling").await;
    let late = case.task("Later live member").await;
    case.submit(&first, 0).await;
    case.submit(&second, 0).await;
    case.submit(&late, 0).await;
    let triage = case.triage("Frozen review cohort").await;
    case.membership(&triage, id(&first), "add").await;
    case.membership(&triage, id(&second), "add").await;
    let batch = prepare_review_batch(case, &triage, &[&first, &second]).await;
    let frozen = batch["members"].clone();
    case.membership(&triage, id(&second), "remove").await;
    case.membership(&triage, id(&late), "add").await;
    let dispatched = claim_prepared_review(case, &batch, batch["revision"].clone()).await;
    ([first, second, late], batch, frozen, dispatched)
}

async fn record_review_siblings(
    case: &Case,
    batch: &Value,
    [first, second]: [&Value; 2],
    [passing, rejected]: [&Value; 2],
) -> (&'static str, bool, &'static str, bool) {
    let pass = case.pass_input(passing, 1).await;
    let mut reject = case.pass_input(rejected, 1).await;
    reject["verdict"] = json!("reject");
    reject
        .as_object_mut()
        .unwrap()
        .remove("acceptance_assessment");
    let input = |members: Value| json!({"batch_id":id(batch),"expected_revision":batch["revision"],"members":members});
    let incomplete = denied(
        case.command(1, "batch_review_record", input(json!([pass])))
            .await,
    );
    let unchanged = case.status(first).await == "review" && case.status(second).await == "review";
    let mut invalid = reject.clone();
    invalid["verdict"] = json!("invalid");
    let invalid_member = denied(
        case.command(1, "batch_review_record", input(json!([pass, invalid])))
            .await,
    );
    let rolled_back =
        case.status(first).await == "review" && attempt_state(case, passing).await == "active";
    case.command(1, "batch_review_record", input(json!([pass, reject])))
        .await
        .unwrap();
    (incomplete, unchanged, invalid_member, rolled_back)
}

async fn start_reject_notice_triages(case: &Case) -> (Value, Value, Value) {
    let implementing = case
        .orchestrate(2, json!({"action":"start","name":"Batch implementation"}))
        .await;
    let reviewing = case
        .orchestrate(1, json!({"action":"start","name":"Batch review"}))
        .await;
    let task = case.task("Batch reject returns to implementation").await;
    case.change_membership(2, &implementing, id(&task), "add")
        .await;
    case.submit(&task, 0).await;
    (implementing, reviewing, task)
}

async fn assert_invalid_policy_retries(case: &Case, batch: &Value) {
    for policy in [
        Value::Null,
        json!("1"),
        json!(true),
        json!(1.5),
        json!(0),
        json!(-1),
    ] {
        assert_eq!(
            denied(
                case.command(
                    0,
                    "batch_claim",
                    json!({"batch_id":id(batch),
            "expected_revision":1,"policy_revision":policy})
                )
                .await
            ),
            "INVALID_INPUT"
        );
    }
}

async fn dispatch_release_and_refuse_discard(case: &Case, batch: &Value, first: &Value) {
    let claim_args = json!({"batch_id":id(batch),"expected_revision":1,
        "policy_revision":batch["policy_revision"]});
    let dispatched = case
        .command(0, "batch_claim", claim_args.clone())
        .await
        .unwrap();
    let claim = &dispatched["claims"][0];
    assert!(!task_state(case, first).await["active_attempt_id"].is_null());
    assert_eq!(
        denied(case.command(0, "batch_claim", claim_args).await),
        "CLAIM_CONFLICT"
    );
    case.command(
        0,
        "batch_release",
        json!({"batch_id":id(batch),
        "members":[{"attempt_id":id(claim),"claim_token":claim["claim_token"]}],
        "reason":"Synthetic bounded check finished"}),
    )
    .await
    .unwrap();
    assert_eq!(
        denied(
            case.command(
                0,
                "batch_discard",
                json!({"batch_id":id(batch),
        "expected_revision":1,"reason":"Historical dispatch still counts"})
            )
            .await
        ),
        "BATCH_ALREADY_CLAIMED"
    );
}

async fn discard_unused_preparation(case: &Case, first: &Value) {
    // Claiming the only member of a plan empties and archives that plan.
    let triage = case.triage("Unused preparation after release").await;
    case.membership(&triage, id(first), "add").await;
    let batch = prepare_implementation_batch(case, &triage, &[first]).await;
    let discard = json!({"batch_id":id(&batch),"expected_revision":1,"reason":"Synthetic planning cancellation"});
    let discarded = case
        .command(0, "batch_discard", discard.clone())
        .await
        .unwrap();
    assert_eq!(discarded["lifecycle"], "discarded");
    assert_eq!(discarded["members"], batch["members"]);
    assert_eq!(discarded["digest"], batch["digest"]);
    let repeated = case.command(0, "batch_discard", discard).await.unwrap();
    assert_eq!(repeated["disposition"], discarded["disposition"]);
    assert_eq!(
        denied(
            case.command(
                0,
                "batch_claim",
                json!({"batch_id":id(&batch),
        "expected_revision":1,"policy_revision":batch["policy_revision"]})
            )
            .await
        ),
        "BATCH_DISCARDED"
    );
    assert!(task_state(case, first).await["active_attempt_id"].is_null());
}

async fn prepare_stale_allocation(case: &Case) -> ([Value; 2], Value) {
    let first = case.task("First frozen allocation").await;
    let second = case.task("Changed frozen allocation").await;
    let triage = case.triage("Atomic dispatch").await;
    case.membership(&triage, id(&first), "add").await;
    case.membership(&triage, id(&second), "add").await;
    let batch = prepare_implementation_batch(case, &triage, &[&first, &second]).await;
    ([first, second], batch)
}

async fn validate_live_replay(case: &Case, dispatched: &Value) -> (Value, Value) {
    let redacted = batches::redact_claims(dispatched);
    assert!(redacted["claims"][0].get("claim_token").is_none());
    let replayed = replay_implementation_claim(case, &redacted).await;
    assert_eq!(replayed["claims"][0]["id"], dispatched["claims"][0]["id"]);
    assert_ne!(
        replayed["claims"][0]["claim_token"],
        dispatched["claims"][0]["claim_token"]
    );
    assert_eq!(
        denied(
            case.command(
                0,
                "work_checkpoint",
                json!({"attempt_id":dispatched["claims"][0]["id"],
        "claim_token":dispatched["claims"][0]["claim_token"],"progress":"Old replay token"})
            )
            .await
        ),
        "STALE_CLAIM"
    );
    (redacted, replayed)
}

async fn dispatch_paused_batch(case: &Case) -> ([Value; 2], Value, Value) {
    let first = case.task("Unaffected paused verdict").await;
    let second = case.task("Stale paused verdict").await;
    case.submit(&first, 0).await;
    case.submit(&second, 0).await;
    let triage = case.triage("Paused batch review").await;
    case.membership(&triage, id(&first), "add").await;
    case.membership(&triage, id(&second), "add").await;
    let batch = prepare_review_batch(case, &triage, &[&first, &second]).await;
    let dispatched = claim_prepared_review(case, &batch, json!(1)).await;
    ([first, second], batch, dispatched)
}

async fn assert_stale_review_writes_nothing(
    case: &Case,
    [first, second]: [&Value; 2],
    args: &Value,
) {
    let mut db = case.fixture.pool.begin().await.unwrap();
    let prepared = batches::prepare(&mut db, PROJECT, "batch_review_record", args)
        .await
        .unwrap();
    // Pause after selection/fence discovery, then invalidate one exact target.
    // This fixture mutation represents a stale accepted preparation; no live
    // installation is used and no member verdict has been published yet.
    sqlx::query("UPDATE checklist.tickets SET current_manifest_id=NULL,revision=revision+1 WHERE project_id=$1 AND id=$2")
        .bind(PROJECT).bind(id(second)).execute(&mut *db).await.unwrap();
    let result = batches::apply(
        &mut db,
        &prepared,
        "batch_review_record",
        args,
        case.subject(1),
    )
    .await
    .map(|work| work.outcome);
    assert_eq!(denied(result), "REVIEW_TARGET_MISMATCH");
    let written: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.reviews WHERE project_id=$1 AND task_id=ANY($2::text[])",
    )
    .bind(PROJECT)
    .bind(vec![id(first), id(second)])
    .fetch_one(&mut *db)
    .await
    .unwrap();
    assert_eq!(written, 0);
    db.rollback().await.unwrap();
}

async fn prepare_implementation_batch(case: &Case, triage: &Value, tasks: &[&Value]) -> Value {
    let revision = triage_revision(case, triage).await;
    let mut selection = Vec::with_capacity(tasks.len());
    for task in tasks {
        selection.push(
            json!({"task_id":id(task),"expected_revision":task_state(case,task).await["revision"]}),
        );
    }
    case.command(
        0,
        "batch_prepare",
        json!({"triage_id":id(triage),"expected_revision":revision,
            "phase":"implementation","tasks":selection}),
    )
    .await
    .unwrap()
}

async fn replay_implementation_claim(case: &Case, redacted: &Value) -> Value {
    let mut db = case.fixture.pool.begin().await.unwrap();
    let replayed = batches::replay_claims(&mut db, PROJECT, redacted, &case.subject(0))
        .await
        .unwrap();
    db.commit().await.unwrap();
    replayed
}
