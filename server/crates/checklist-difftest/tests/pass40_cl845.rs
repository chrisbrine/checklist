//! Pass 40 (CL-845): Reproduce the 18 December production `OBJECT_EFFECT_UNPROVED`
//! failure under a restricted `checklist_recovery` PostgreSQL role missing
//! `project_work_fences` grants, verify permanently failed cleanup jobs are
//! visible via `my_work`, `cleanup_job_list`, and `cleanup_job_get`, then apply
//! migration `070262`, retry via `cleanup_job_retry`, and prove safe completion
//! without removing still-referenced files.

#[path = "identity/fixtures.rs"]
pub mod identity_fixture;
#[path = "identity_support/owner_scope.rs"]
pub mod owner_scope;
#[path = "identity_support/permit.rs"]
pub mod permit;
#[path = "retention_records/s3_loopback.rs"]
pub mod s3_loopback;

#[path = "pass40_cl845/cancel_guards.rs"]
mod cancel_guards;
#[path = "pass40_cl845/checks.rs"]
mod checks;
#[path = "pass40_cl845/open_operations.rs"]
mod open_operations;
#[path = "pass40_cl845/role.rs"]
mod role;
#[path = "pass40_cl845/s3.rs"]
mod s3;
#[path = "pass40_cl845/support.rs"]
mod support;

use checklist_store_runtime::retention_records as store;
use checklist_store_runtime::retention_records::Retention;
use identity_fixture::PROJECT;

#[tokio::test]
async fn cl845_stuck_done_evidence_reproduces_surfaces_and_completes_after_grant_and_retry() {
    let f = support::init_fixture().await;
    let store_s3 = s3::TestS3::start().await;
    let seeded = support::seed_done_ticket_with_shared_and_eligible(&f, &store_s3).await;

    let turn = store::closed_turn(&f.store, PROJECT, &seeded.ticket_id)
        .await
        .expect("closed_turn");
    assert_eq!(turn["cause"], "done_evidence", "{turn}");
    let job_id = turn["id"].as_str().expect("storage job id").to_owned();

    let rec_role = role::RecoveryRole::create(&f.pool).await;
    let rec_pool = rec_role.connect().await;
    let service = Retention::new(f.store.clone(), f.service.clone(), &[51; 32]);

    // 1. Reproduce the 4 failed attempts under restricted checklist_recovery without
    //    project_work_fences privileges -> OBJECT_EFFECT_UNPROVED, 0 intents, files intact.
    support::exhaust_worker_attempts(&f, &rec_pool, &store_s3, &job_id).await;
    checks::assert_failed_state_and_files_intact(&f, &store_s3, &seeded, &job_id).await;

    // 2. Verify permanently failed cleanup visibility in cleanup_job_list/get and my_work,
    //    and prove active done_evidence refuses cleanup_job_cancel before retry.
    let worker = cancel_guards::enroll_cleanup_worker(&f).await;
    checks::assert_cleanup_reads_report_failed(&f, &service, &seeded.ticket_id, &job_id).await;
    checks::assert_my_work_surfaces_failed_cleanup(&f, &job_id).await;
    cancel_guards::assert_done_evidence_cannot_cancel(&f, &service, &worker, &job_id).await;

    // 3. Apply migration 070262 grant repair, retry via cleanup_job_retry, and complete safely.
    role::apply_grant_migration(&f.pool, &rec_role.name).await;
    checks::retry_via_command_and_verify_reset(&f, &service, &job_id).await;
    support::run_worker_to_completion(&f, &rec_pool, &store_s3, &job_id).await;
    checks::assert_completed_safely_and_cleared_from_my_work(&f, &store_s3, &seeded, &job_id).await;

    // 4. Prove media_round_delete exact recheck also succeeds under the repaired recovery role.
    checks::assert_round_recheck_succeeds_under_recovery_role(&f, &rec_pool).await;

    // 5. Prove cleanup_job_cancel/get/retry state & authorization guards (f-1) and f-3 details isolation.
    cancel_guards::assert_cancel_and_state_guards(&f, &service, &worker).await;

    rec_pool.close().await;
    rec_role.drop(&f.pool).await;
}
