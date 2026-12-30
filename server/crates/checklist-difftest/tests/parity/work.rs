mod batch;
mod children;
mod interrupted_ops;
mod returned;
mod triage_cases;

use super::{
    tickets::{queued_ticket, seed_project},
    work_fence::wait_for_work_waiters,
    work_support::{CAPS, claim_args, claim_authority, data, status, wire, worker_intent},
};
use crate::{
    assembly::{Assembly, binding, json_response, send},
    identity_fixture::PROJECT,
};
use checklist_store_identity::Credentials;
use reqwest::StatusCode;
use serde_json::{Value, json};

const AUTHORITY: &str = include_str!("../../fixtures/3C/scenarios.json");
const REVIEW: &str = include_str!("../../fixtures/3D/scenarios.json");
#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires the assembled claim route and shared project work fence"
)]
async fn claim_rechecks_the_status_category_after_the_remap_writer_commits() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let (key, machine) = server.machine(CAPS).await;
    let worker = server
        .enroll(&machine, &key, &binding("worker", "claim-remap-race", CAPS))
        .await;
    let ticket = queued_ticket(&server, "Remapped while claiming").await;
    let admission = server.mint(&worker).await;
    let mut status_writer = server.db.pool.begin().await.unwrap();
    checklist_store_core::lock_project_work(&mut status_writer, PROJECT)
        .await
        .unwrap();

    let args = claim_args(&ticket, 1);
    let claim = send(server.command("work_claim", Some(PROJECT), &args, &worker, &admission));
    tokio::pin!(claim);
    tokio::select! {
        () = wait_for_work_waiters(&server, 1) => (),
        _ = &mut claim => panic!("claim finished before the conflicting writer committed"),
    }
    sqlx::query(
        "UPDATE checklist.statuses SET category='parked',revision=revision+1
        WHERE project_id=$1 AND id='queued'",
    )
    .bind(PROJECT)
    .execute(&mut *status_writer)
    .await
    .unwrap();
    status_writer.commit().await.unwrap();

    let (status, refused) = wire(claim.await).await;
    assert!(!status.is_success());
    assert_eq!(refused["error"]["code"], "INVALID_TRANSITION");
    let attempts: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.attempts
        WHERE project_id=$1 AND task_id=$2",
    )
    .bind(PROJECT)
    .bind(&ticket)
    .fetch_one(&server.db.pool)
    .await
    .unwrap();
    assert_eq!(attempts, 0);
    assert_eq!(ticket_revision(&server, &ticket).await, 1);
}

#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled Triage membership and atomic group transitions"
)]
async fn stale_group_transition_cannot_apply_after_a_same_caller_move() {
    triage_cases::stale_group_transition_cannot_apply_after_a_same_caller_move().await;
}

#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled authority and project routes"
)]
async fn concurrent_claims_owner_assignment_and_live_token_rotation() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let fixture: Value = serde_json::from_str(AUTHORITY).expect("checked-in baseline fixture");
    let (key, machine) = server.machine(CAPS).await;
    let a = server
        .enroll(&machine, &key, &binding("worker", "claim-a", CAPS))
        .await;
    let b = server
        .enroll(&machine, &key, &binding("worker", "claim-b", CAPS))
        .await;

    let ticket = queued_ticket(&server, "Two independent workers").await;
    let args = claim_args(&ticket, 1);
    let a_admission = server.mint(&a).await;
    let b_admission = server.mint(&b).await;
    let call = |caller, intent| server.command("work_claim", Some(PROJECT), &args, caller, intent);
    let (a_reply, b_reply) =
        tokio::join!(send(call(&a, &a_admission)), send(call(&b, &b_admission)));
    let (winner, intent, reply, refused) = match (a_reply.status(), b_reply.status()) {
        (StatusCode::OK, error) if !error.is_success() => (&a, &a_admission, a_reply, b_reply),
        (error, StatusCode::OK) if !error.is_success() => (&b, &b_admission, b_reply, a_reply),
        _ => panic!("exactly one competing claim must commit"),
    };
    let first = data(reply, "implementation claim").await;
    let (_, refusal) = wire(refused).await;
    let code = refusal["error"]["code"]
        .as_str()
        .expect("claim refusal code");
    assert!(matches!(code, "CLAIM_CONFLICT" | "REVISION_CONFLICT"));
    assert_eq!(first["task"]["status_category"], fixture["claim"]["status"]);

    let receipt = format!("/v1/commands/{}", intent.id);
    let (_, observed) = json_response(server.get(&receipt, winner), StatusCode::OK).await;
    assert!(observed["data"].get("claim_token").is_none());
    let repeated = data(send(call(winner, intent)).await, "same claim admission").await;
    assert_eq!(first["id"], repeated["id"]);
    assert!(first["claim_token"].is_string() && repeated["claim_token"].is_string());
    assert!(
        first["claim_token"] != repeated["claim_token"],
        "claim replay did not rotate authority"
    );
    let active: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.attempts WHERE project_id=$1 AND task_id=$2",
    )
    .bind(PROJECT)
    .bind(&ticket)
    .fetch_one(&server.db.pool)
    .await
    .unwrap();
    assert_eq!(active, 1);

    let owned = queued_ticket(&server, "Reserved for the owner").await;
    sqlx::query("UPDATE checklist.tickets SET details=details || '{\"planned_assignee\":\"human\"}'::jsonb WHERE project_id=$1 AND id=$2")
        .bind(PROJECT).bind(&owned).execute(&server.db.pool).await.unwrap();
    let (_, denied) =
        wire(worker_intent(&server, winner, "work_claim", &claim_args(&owned, 1)).await).await;
    assert_eq!(denied["error"]["code"], fixture["claim"]["owner"]);
}

#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled authority, Triage, submission, review and delivery"
)]
async fn review_returns_keep_the_original_implementation_triage_and_exact_holder_notice() {
    returned::review_returns_keep_the_original_implementation_triage_and_exact_holder_notice()
        .await;
}

async fn membership(server: &Assembly, ticket: &str) -> Option<String> {
    sqlx::query_scalar(
        "SELECT triage_id::text FROM checklist.triage_memberships
        WHERE project_id=$1 AND task_id=$2 AND exited_at IS NULL",
    )
    .bind(PROJECT)
    .bind(ticket)
    .fetch_optional(&server.db.pool)
    .await
    .unwrap()
}

#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled Triage, claim, completion and takeover hooks"
)]
async fn helper_claim_keeps_orchestrator_triage_and_blocks_atomic_group_transition() {
    triage_cases::helper_claim_keeps_orchestrator_triage_and_blocks_atomic_group_transition().await;
}

async fn ticket_revision(server: &Assembly, ticket: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT revision::bigint FROM checklist.tickets WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(ticket)
    .fetch_one(&server.db.pool)
    .await
    .unwrap()
}

#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires brokered parent and child claims with weighted lane reservations"
)]
async fn weighted_child_lane_fences_a_sibling_until_the_first_child_releases() {
    children::weighted_child_lane_fences_a_sibling_until_the_first_child_releases().await;
}

#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled work health, history and signed human requests"
)]
async fn accepted_child_progress_keeps_parent_authority_and_owner_answer_reconciles_known_wait() {
    children::accepted_child_progress_keeps_parent_authority_and_owner_answer_reconciles_known_wait().await;
}

#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires the assembled review batch and Triage commands"
)]
async fn frozen_review_batch_claims_only_the_original_members() {
    batch::frozen_review_batch_claims_only_the_original_members().await;
}

#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires broker re-enrollment and Triage authority hooks"
)]
async fn compatible_broker_reenrollment_requires_resume_and_changed_roles_fence_authority() {
    triage_cases::compatible_broker_reenrollment_requires_resume_and_changed_roles_fence_authority(
    )
    .await;
}

async fn triage(server: &Assembly, endpoint: &str, id: &str) -> Value {
    let (_, response) = json_response(
        server.get_query(
            endpoint,
            &server.db.owner,
            &[("triage_id", id), ("include_archived", "true")],
        ),
        StatusCode::OK,
    )
    .await;
    let data = &response["data"];
    data["groups"]
        .as_array()
        .and_then(|items| items.iter().find(|item| item["id"] == id))
        .unwrap_or(data)
        .clone()
}

#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled S3 report staging and removal fences"
)]
async fn interrupted_report_and_batch_return_unknown_recoverable_receipts() {
    interrupted_ops::interrupted_report_and_batch_return_unknown_recoverable_receipts().await;
}

#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires current broker generation and assembled recovery routes"
)]
async fn fenced_claim_cannot_checkpoint_or_recover_without_current_evidence() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let caps = [CAPS, &["work_recover"]].concat();
    let (key, machine) = server.machine(&caps).await;
    let mut identity = binding("worker", "recover-exact-generation", &caps);
    identity.roles.insert("reviewer".into());
    let actor = server.enroll(&machine, &key, &identity).await;
    let ticket = queued_ticket(&server, "Generation-fenced claim").await;
    let attempt = data(
        worker_intent(&server, &actor, "work_claim", &claim_args(&ticket, 1)).await,
        "active work before re-enrollment",
    )
    .await;
    let carried = server.enroll(&machine, &key, &identity).await;
    assert_eq!(carried.issuer_id, actor.issuer_id);
    assert_ne!(carried.issuer_generation, actor.issuer_generation);
    let mut checkpoint = claim_authority(&attempt);
    checkpoint["progress"] = json!("Same-binding re-enrollment keeps active claim");
    let carried_cp = data(
        worker_intent(&server, &carried, "work_checkpoint", &checkpoint).await,
        "same-binding re-enrollment carries active claim",
    )
    .await;
    assert!(identity.roles.remove("reviewer"));
    let fenced = server.enroll(&machine, &key, &identity).await;
    let baseline: Value = serde_json::from_str(AUTHORITY).expect("checked-in baseline fixture");
    assert_eq!(fenced.issuer_id, actor.issuer_id);
    assert_ne!(fenced.issuer_generation, carried.issuer_generation);
    checkpoint["progress"] = json!("Role-changed generation must not checkpoint");
    let (_, refused) =
        wire(worker_intent(&server, &fenced, "work_checkpoint", &checkpoint).await).await;
    assert_eq!(
        refused["error"]["code"],
        baseline["recovery"]["stale_generation"]
    );

    let revision = ticket_revision(&server, &ticket).await;
    let response = server.owner_command("work_recover", Some(PROJECT), &json!({
        "task_id":ticket,"attempt_id":attempt["id"],"expected_revision":revision,
        "expected_attempt_revision":carried_cp["revision"],
        "reason":"Recovery needs exact protected evidence","action":"confirm_stopped_revoke",
    })).await;
    let (_, refused) = wire(response).await;
    assert_eq!(refused["error"]["code"], "NATIVE_CLOSURE_UNPROVEN");
    assert_eq!(ticket_revision(&server, &ticket).await, revision);
    let state: String = sqlx::query_scalar(
        "SELECT state FROM checklist.attempts
        WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(attempt["id"].as_str().unwrap())
    .fetch_one(&server.db.pool)
    .await
    .unwrap();
    assert_eq!(state, "active");
}

async fn start_triage(server: &Assembly, actor: &Credentials, name: &str, step: &str) -> Value {
    let args = json!({"action":"start","name":name});
    data(
        worker_intent(server, actor, "triage_orchestrate", &args).await,
        step,
    )
    .await
}
