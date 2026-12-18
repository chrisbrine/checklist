//! Opt-in CL-680 production-scale measurement (`--ignored recheck_and_preview_refs --nocapture`).
//! Seeds ~20,000 storage jobs (120,000 items), detached `cleanup_previews` and >2 MB
//! `epic_unproven_sources` (`payload_too_large`) records, then measures corpus/removal fence
//! holds and concurrent foreground command insert waits for cleanup-worker recheck,
//! `closed_turn` (`done_evidence`), and `retire_cleanup_previews`.

use super::fence_measure::observe;
use super::identity_fixture::PROJECT;
use super::mock_s3::MockS3;
use super::recheck_fixture::{
    init_recheck_fixture, insert_ticket_at, seed_detached_previews, seed_done_ticket_with_backup,
    seed_large_workflow, seed_recheck_job,
};
use super::support::seed_bulk_storage_jobs;
use checklist_object_recovery::cleanup::Step;
use checklist_store_runtime::production::recheck_retention_object;
use checklist_store_runtime::retention_records as store;

pub(crate) async fn recheck_and_preview_refs_fence_hold_at_production_scale() {
    let f = init_recheck_fixture().await;
    let s3 = MockS3::start(None).await;
    insert_ticket_at(&f, PROJECT, "holder-ticket", "RT-12", "open", 0).await;
    let (cleanup, permit, _obj) =
        seed_recheck_job(&f, &s3, "done-worker-20k", "worker-20k-att", 10).await;
    seed_done_ticket_with_backup(&f, &s3, "done-turn-20k", "turn-20k-att", 11).await;

    seed_bulk_storage_jobs(&f, "unrelated-shared-att", 20_000).await;
    seed_detached_previews(&f, 400, 32 * 1024).await;
    for idx in 1..=4 {
        seed_large_workflow(&f, &format!("large-20k-{idx}"), "no-match-token").await;
    }
    sqlx::query(
        "ANALYZE checklist.storage_jobs, checklist.storage_job_items,
                 checklist.cleanup_previews, checklist.epic_unproven_sources,
                 checklist.payloads, checklist.payload_parts",
    )
    .execute(&f.pool)
    .await
    .unwrap();

    let worker = observe(&f, async {
        let step = cleanup
            .step_exact(permit, recheck_retention_object)
            .await
            .unwrap();
        assert_eq!(step, Step::Admitted);
    })
    .await;
    let done = observe(&f, async {
        let res = store::closed_turn(&f.store, PROJECT, "done-turn-20k")
            .await
            .unwrap();
        assert_eq!(res["cause"], "done_evidence");
    })
    .await;
    let previews = observe(&f, async {
        let res = store::retire_cleanup_previews(&f.store, PROJECT, None)
            .await
            .unwrap();
        assert_eq!(res, (1, Some("exp-unreferenced".into())));
    })
    .await;

    worker.report("CL-680 cleanup_worker_recheck (20k jobs + 400x32KiB previews + 4x2.1MB large)");
    done.report("CL-680 closed_turn done_evidence (20k jobs + 400x32KiB previews + 4x2.1MB large)");
    previews
        .report("CL-680 retire_cleanup_previews (20k jobs + 400x32KiB previews + 4x2.1MB large)");
}
