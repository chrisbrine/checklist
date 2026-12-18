//! CL-680 deterministic PostgreSQL 19 tests:
//! 1. Cleanup-worker recheck runs `preview_refs` corpus scans outside `epic_reference_fence FOR UPDATE`.
//! 2. `preview_refs` corpus scans (`cleanup_previews` + `large_records`) run outside the fence for
//!    sweeps (`closed_turn` done_evidence/purge and `retire_cleanup_previews`).
//! 3. Concurrent writes to `cleanup_previews` and `large_records` (including unchanged-reason
//!    updates under migration 070218) after prescan are caught under the fence without weakening
//!    reference or removal-fence invariants, and deletions are respected.
//! 4. AC[2]: `lifecycle.rs` prescan `PURGE_LIMIT` overflow does not re-scan `commands` under the
//!    corpus fence, while concurrent expiry below the limit is never falsely refused.

use super::identity_fixture::{Fixture, OTHER_PROJECT, OWNER_PRINCIPAL, PROJECT};
use super::mock_s3::{CopyHook, MockS3};
use super::recheck_fixture::{
    init_recheck_fixture, insert_payload, insert_ticket_at, seed_detached_previews,
    seed_done_ticket_with_backup, seed_large_workflow, seed_recheck_job, set_closed_policy,
};
use super::table_gate::{TableWait, table_waits};
use checklist_domain::retention_records::ClosedPolicy;
use checklist_object_recovery::cleanup::Step;
use checklist_store_runtime::production::recheck_retention_object;
use checklist_store_runtime::retention_records as store;
use serde_json::json;
use std::time::Duration;
use tokio::sync::oneshot;

fn assert_all_payload_reads_unfenced(waits: &[TableWait], label: &str) {
    assert!(!waits.is_empty(), "{label}: expected payload_parts reads");
    for wait in waits {
        assert!(
            wait.fence_free,
            "{label}: payload_parts read ran while holding epic_reference_fence FOR UPDATE: {}",
            wait.query
        );
    }
}

pub(crate) async fn cleanup_worker_recheck_runs_preview_refs_outside_corpus_fence() {
    let f = init_recheck_fixture().await;
    let s3 = MockS3::start(None).await;
    seed_detached_previews(&f, 4, 4096).await;
    seed_large_workflow(&f, "large-wf-1", "unrelated-token").await;
    let (cleanup, permit, _obj) = seed_recheck_job(&f, &s3, "done-recheck", "recheck-att", 1).await;

    let op = cleanup.step_exact(permit, recheck_retention_object);
    let (step, waits) = table_waits(&f.pool, "checklist.payload_parts", op).await;
    assert_eq!(step.unwrap(), Step::Admitted);
    assert_all_payload_reads_unfenced(&waits, "cleanup_worker_recheck");
}

pub(crate) async fn preview_refs_scans_run_outside_corpus_fence_for_sweeps() {
    let f = init_recheck_fixture().await;
    let s3 = MockS3::start(None).await;
    seed_detached_previews(&f, 4, 4096).await;
    seed_large_workflow(&f, "large-wf-sweep", "unrelated-token").await;
    seed_done_ticket_with_backup(&f, &s3, "done-sweep", "sweep-att", 2).await;

    let done_op = store::closed_turn(&f.store, PROJECT, "done-sweep");
    let (done_res, waits) = table_waits(&f.pool, "checklist.payload_parts", done_op).await;
    assert_eq!(done_res.unwrap()["cause"], "done_evidence");
    assert_all_payload_reads_unfenced(&waits, "closed_turn(done_evidence)");

    assert_retire_preview_unfenced(&f).await;
    assert_closed_purge_unfenced(&f).await;
}

async fn assert_retire_preview_unfenced(f: &Fixture) {
    insert_ticket_at(f, PROJECT, "prev-holder", "RT-3", "open", 0).await;
    sqlx::query(
        "INSERT INTO checklist.cleanup_previews(project_id,id,preview_id,task_id,revision,
             task_revision,settings_revision,plan_fingerprint,created_at,historical,details)
         VALUES ($1,'exp-preview','exp-token','prev-holder',1,1,1,'fixture',
                 clock_timestamp()-interval '25 hours',false,'{}')",
    )
    .bind(PROJECT)
    .execute(&f.pool)
    .await
    .unwrap();
    let retire_op = store::retire_cleanup_previews(&f.store, PROJECT, None);
    let (retire_res, waits) = table_waits(&f.pool, "checklist.payload_parts", retire_op).await;
    assert_eq!(retire_res.unwrap(), (1, Some("exp-preview".into())));
    assert_all_payload_reads_unfenced(&waits, "retire_cleanup_previews");
}

async fn assert_closed_purge_unfenced(f: &Fixture) {
    let purge_policy = ClosedPolicy {
        closed_days: 3,
        closed_purge_enabled: true,
        done_evidence_enabled: false,
    };
    set_closed_policy(f, purge_policy).await;
    insert_ticket_at(f, PROJECT, "aged-sweep-purge", "RT-19", "done", 10).await;
    let purge_op = store::closed_turn(&f.store, PROJECT, "aged-sweep-purge");
    let (purge_res, waits) = table_waits(&f.pool, "checklist.payload_parts", purge_op).await;
    assert_eq!(purge_res.unwrap()["task"]["purged"], true);
    assert_all_payload_reads_unfenced(&waits, "closed_turn(purge)");
}

pub(crate) async fn concurrent_preview_and_large_record_writes_after_prescan_are_caught() {
    race_cleanup_worker_copy_insert().await;
    race_closed_turn_preview_insert_and_delete().await;
    race_closed_turn_large_record_in_place_update().await;
}

async fn race_cleanup_worker_copy_insert() {
    let f = init_recheck_fixture().await;
    let (entered_tx, entered_rx) = oneshot::channel();
    let (release_tx, release_rx) = oneshot::channel();
    let hook = CopyHook {
        entered: entered_tx,
        release: release_rx,
    };
    let s3 = MockS3::start(Some(hook)).await;
    seed_detached_previews(&f, 2, 1024).await;
    let (cleanup, permit, obj_id) =
        seed_recheck_job(&f, &s3, "done-copy-race", "copy-race-att", 4).await;

    let step_fut = cleanup.step_exact(permit, recheck_retention_object);
    let race_fut = async {
        tokio::time::timeout(Duration::from_secs(10), entered_rx)
            .await
            .expect("step_exact did not reach Trash copy")
            .unwrap();
        let body = json!({"pinned_object": obj_id.to_string()}).to_string();
        let payload = insert_payload(&f, body.as_bytes()).await;
        sqlx::query(
            "INSERT INTO checklist.cleanup_previews(project_id,id,preview_id,task_id,revision,
                 task_revision,settings_revision,plan_fingerprint,created_at,historical,details,payload_id)
             VALUES ($1,'late-copy-prev','late-copy-tok','foreign-holder',1,1,1,'fixture',
                     clock_timestamp(),true,'{}',$2)",
        )
        .bind(OTHER_PROJECT)
        .bind(payload)
        .execute(&f.pool)
        .await
        .unwrap();
        let _ = release_tx.send(());
    };
    let (step, ()) = tokio::join!(step_fut, race_fut);
    assert_eq!(
        step.unwrap(),
        Step::Recorded,
        "a cleanup_preview inserted during Trash copy must block admission"
    );
    let state: (String, Option<String>) =
        sqlx::query_as("SELECT state, reason FROM checklist.storage_job_items WHERE object_id=$1")
            .bind(obj_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(
        state,
        ("retained".into(), Some("eligibility_changed".into()))
    );
}

async fn race_closed_turn_preview_insert_and_delete() {
    let f = init_recheck_fixture().await;
    let s3 = MockS3::start(None).await;
    seed_detached_previews(&f, 2, 1024).await;
    let obj_ins = seed_done_ticket_with_backup(&f, &s3, "done-race-ins", "race-ins-att", 5).await;
    let obj_del = seed_done_ticket_with_backup(&f, &s3, "done-race-del", "race-del-att", 6).await;

    let body = json!({"ref_obj": obj_del.to_string()}).to_string();
    let del_payload = insert_payload(&f, body.as_bytes()).await;
    sqlx::query(
        "INSERT INTO checklist.cleanup_previews(project_id,id,preview_id,task_id,revision,
             task_revision,settings_revision,plan_fingerprint,created_at,historical,details,payload_id)
         VALUES ($1,'soon-deleted','soon-del-tok','foreign-holder',1,1,1,'fixture',
                 clock_timestamp(),true,'{}',$2)",
    )
    .bind(OTHER_PROJECT)
    .bind(del_payload)
    .execute(&f.pool)
    .await
    .unwrap();

    run_behind_project_fence(&f, "done-race-ins", async {
        let body = json!({"ref_obj": obj_ins.to_string()}).to_string();
        let payload = insert_payload(&f, body.as_bytes()).await;
        sqlx::query(
            "INSERT INTO checklist.cleanup_previews(project_id,id,preview_id,task_id,revision,
                 task_revision,settings_revision,plan_fingerprint,created_at,historical,details,payload_id)
             VALUES ($1,'late-ins-prev','late-ins-tok','foreign-holder',1,1,1,'fixture',
                     clock_timestamp(),true,'{}',$2)",
        )
        .bind(OTHER_PROJECT)
        .bind(payload)
        .execute(&f.pool)
        .await
        .unwrap();
    })
    .await;
    assert_eq!(
        latest_done_reason(&f, "done-race-ins").await,
        Some("shared_reference".into())
    );

    run_behind_project_fence(&f, "done-race-del", async {
        sqlx::query("DELETE FROM checklist.cleanup_previews WHERE id='soon-deleted'")
            .execute(&f.pool)
            .await
            .unwrap();
    })
    .await;
    assert_eq!(
        latest_done_reason(&f, "done-race-del").await,
        None,
        "a preview deleted before the fence must not falsely retain the object"
    );
}

async fn race_closed_turn_large_record_in_place_update() {
    let f = init_recheck_fixture().await;
    let s3 = MockS3::start(None).await;
    seed_large_workflow(&f, "mutable-large", "not-matching-yet").await;
    let obj_id = seed_done_ticket_with_backup(&f, &s3, "done-large-upd", "large-upd-att", 7).await;

    run_behind_project_fence(&f, "done-large-upd", async {
        // Update workflow_records in-place with a new >2MB payload naming obj_id:
        // migration 070218 keeps the epic_unproven_sources row untouched because
        // reason remains 'payload_too_large'.
        let body = json!({"pad": "y".repeat(2_100_000), "ref": obj_id.to_string()}).to_string();
        let new_payload = insert_payload(&f, body.as_bytes()).await;
        sqlx::query(
            "UPDATE checklist.workflow_records SET revision=revision+1, payload_id=$1
             WHERE id='mutable-large'",
        )
        .bind(new_payload)
        .execute(&f.pool)
        .await
        .unwrap();
    })
    .await;
    assert_eq!(
        latest_done_reason(&f, "done-large-upd").await,
        Some("shared_reference".into()),
        "in-place large_record update must be caught under the fence"
    );
}

async fn run_behind_project_fence(
    f: &Fixture,
    ticket: &str,
    race: impl std::future::Future<Output = ()>,
) {
    let mut fence = f.pool.begin().await.unwrap();
    sqlx::query(
        "SELECT epoch FROM checklist.project_removal_fences WHERE project_id=$1 FOR UPDATE",
    )
    .bind(PROJECT)
    .execute(&mut *fence)
    .await
    .unwrap();
    let driver = async {
        wait_lock(&f.pool, "%project_removal_fences%FOR UPDATE%").await;
        race.await;
        fence.commit().await.unwrap();
    };
    let (turn, ()) = tokio::join!(store::closed_turn(&f.store, PROJECT, ticket), driver);
    assert_eq!(turn.unwrap()["cause"], "done_evidence");
}

async fn latest_done_reason(f: &Fixture, ticket: &str) -> Option<String> {
    sqlx::query_scalar(
        "SELECT i.reason FROM checklist.storage_job_items i
         JOIN checklist.storage_jobs j ON j.id=i.job_id
         WHERE j.project_id=$1 AND j.task_id=$2 AND j.cause='done_evidence'
         ORDER BY j.storage_order DESC LIMIT 1",
    )
    .bind(PROJECT)
    .bind(ticket)
    .fetch_one(&f.pool)
    .await
    .unwrap()
}

pub(crate) async fn purge_limit_overflow_does_not_rescan_commands_under_corpus_fence() {
    let purge_policy = ClosedPolicy {
        closed_days: 3,
        closed_purge_enabled: true,
        done_evidence_enabled: false,
    };
    let f = init_recheck_fixture().await;
    set_closed_policy(&f, purge_policy).await;
    insert_ticket_at(&f, PROJECT, "overflow-ticket", "RT-20", "done", 10).await;
    seed_matching_receipts(&f, "overflow-ticket", 20_001).await;

    let turn = store::closed_turn(&f.store, PROJECT, "overflow-ticket");
    let (res, waits) = table_waits(&f.pool, "checklist.commands", turn).await;
    let res = res.unwrap();
    assert_eq!(res["reason"], "PURGE_LIMIT", "{res}");

    let fenced_full_scans: Vec<_> = waits
        .iter()
        .filter(|w| !w.fence_free && !w.query.contains("write_xid"))
        .collect();
    assert!(
        fenced_full_scans.is_empty(),
        "PURGE_LIMIT overflow fell back to full commands scan under corpus fence: {:?}",
        fenced_full_scans
            .iter()
            .map(|w| w.query.as_str())
            .collect::<Vec<_>>()
    );
    assert_borderline_expiry_purges(purge_policy).await;
}

async fn assert_borderline_expiry_purges(purge_policy: ClosedPolicy) {
    // Concurrent expiry control: dropping matches from 20,001 to 20,000 before the
    // fence must allow the purge to succeed instead of falsely refusing PURGE_LIMIT.
    let f2 = init_recheck_fixture().await;
    set_closed_policy(&f2, purge_policy).await;
    insert_ticket_at(&f2, PROJECT, "borderline-ticket", "RT-21", "done", 10).await;
    seed_matching_receipts(&f2, "borderline-ticket", 20_001).await;
    let mut fence = f2.pool.begin().await.unwrap();
    sqlx::query("SELECT epoch FROM checklist.store_removal_fence FOR UPDATE")
        .execute(&mut *fence)
        .await
        .unwrap();
    let driver = async {
        wait_lock(&f2.pool, "%store_removal_fence%FOR UPDATE%").await;
        sqlx::query(
            "UPDATE checklist.commands SET state='expired', result=NULL
             WHERE command_id='ovf-borderline-ticket-1'",
        )
        .execute(&f2.pool)
        .await
        .unwrap();
        fence.commit().await.unwrap();
    };
    let (res2, ()) = tokio::join!(
        store::closed_turn(&f2.store, PROJECT, "borderline-ticket"),
        driver
    );
    let res2 = res2.unwrap();
    assert_eq!(res2["task"]["purged"], true, "{res2}");
}

async fn seed_matching_receipts(f: &Fixture, ticket: &str, count: i64) {
    sqlx::query(
        "INSERT INTO checklist.commands(principal,command_id,project_id,method,legacy_digest,
             state,result,semantic_committed)
         SELECT $1,'ovf-'||$2||'-'||n,$3,'task_get','hash','succeeded',
                jsonb_build_object('task_id',$2),true
         FROM generate_series(1,$4) n",
    )
    .bind(OWNER_PRINCIPAL)
    .bind(ticket)
    .bind(PROJECT)
    .bind(count)
    .execute(&f.pool)
    .await
    .unwrap();
    sqlx::query("ANALYZE checklist.commands")
        .execute(&f.pool)
        .await
        .unwrap();
}

async fn wait_lock(pool: &sqlx::PgPool, pattern: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let sql = "SELECT pid FROM pg_stat_activity WHERE datname=current_database() \
               AND wait_event_type='Lock' AND query LIKE $1 LIMIT 1";
    while tokio::time::Instant::now() < deadline {
        let hit: Option<i32> = sqlx::query_scalar(sql)
            .bind(pattern)
            .fetch_optional(pool)
            .await
            .unwrap();
        if hit.is_some() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(3)).await;
    }
    panic!("timed out waiting for lock matching {pattern}");
}
