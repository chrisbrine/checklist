use super::storage_cases::storage_cases;

mod archive;
mod attachment;
#[path = "../object_retention/backup_identity.rs"]
mod backup_identity;
#[path = "../scenario_support/backup_paths.rs"]
mod backup_paths;
mod clear_schedule;
mod imports;
mod projection;
mod restore;
mod retention;
mod worker;

use super::tickets::{queued_ticket, seed_project};
use super::upload::{
    app_transfer, operation_result, publish_upload, signed_at, upload, wait_for_transfer_end,
};

pub(super) use worker::private_worker_command;

const OBJECT: &str = include_str!("../../fixtures/4A/managed-range.json");

async fn owner_storage_action(
    server: &crate::assembly::Assembly,
    method: &str,
    args: serde_json::Value,
) -> serde_json::Value {
    use crate::identity_fixture::PROJECT;
    let reply = server.owner_command(method, Some(PROJECT), &args).await;
    operation_result(server, reply, Some(PROJECT)).await["data"].clone()
}

storage_cases! {
    archive::changed_ticket_invalidates_purge_preview_without_removing_ticket =>
        "requires assembled retention command and preview hooks",
    archive::archive_cleanup_undo_keeps_the_exact_garage_original =>
        "requires assembled archive preview, undo and real protected bytes",
    attachment::published_object_serves_the_exact_paired_range_then_releases_hold =>
        "requires the production signer, transfer edge and Garage",
    attachment::attachment_leases_label_the_preview_and_preserve_the_exact_original =>
        "requires assembled attachment leases and the real transfer edge",
    imports::staged_project_bytes_import_and_replay_with_inert_history =>
        "requires assembled transfer upload, import and recovery workers",
    imports::import_later_work_blocks_rollback_and_purge_retires_history =>
        "requires assembled import and permanent purge",
    restore::signed_managed_restore_reaches_original_receipt_and_fences_a_separate_copy =>
        "requires the private recovery process",
    restore::queued_backup_wait_returns_pending_past_socket_idle =>
        "requires the assembled HTTPS listener and private operation queue",
    projection::operator_registers_captured_projection_for_signed_exact_part_transfer =>
        "requires the private operator and portable transfer edge",
    retention::signed_keep_count_prunes_the_old_verified_generation_only =>
        "requires signed backup commands, the private worker and PostgreSQL 19 tools",
    clear_schedule::clear_schedule_pages_stay_frozen_and_signed_apply_rechecks_current_state =>
        "requires signed clear schedules and assembled cleanup dispatch",
}

#[cfg(target_os = "linux")]
#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires the recovery process and the gate runner's marker tmpfs"
)]
async fn recovery_descriptor_publishes_ready_only_after_lock_verification() {
    use crate::assembly::Assembly;
    use std::{path::Path, time::Duration};
    use worker::PrivateWorker;

    let server = Assembly::start().await;
    let marker = Path::new("/run/checklist-recovery/ready");
    assert!(!marker.exists(), "fresh service-gate tmpfs");
    let mut lock = server.db.pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(0x434c_3349_4230_i64)
        .execute(&mut *lock)
        .await
        .unwrap();
    let (refused, _) = private_worker_command(&server, true).await;
    assert_worker_refused(refused).await;
    assert!(!marker.exists());
    lock.rollback().await.unwrap();

    let (mut worker, _) = private_worker_command(&server, true).await;
    let mut worker = PrivateWorker(
        worker
            .stderr(std::process::Stdio::inherit())
            .spawn()
            .unwrap(),
    );
    tokio::time::timeout(Duration::from_secs(10), wait_for_ready(&mut worker, marker))
        .await
        .expect("descriptor worker verifies authority and publishes readiness");
}

#[cfg(target_os = "linux")]
async fn assert_worker_refused(mut command: std::process::Command) {
    use std::{io::Read, process::Stdio, time::Duration};
    use worker::PrivateWorker;

    let mut worker = PrivateWorker(command.stderr(Stdio::piped()).spawn().unwrap());
    let status = tokio::time::timeout(Duration::from_secs(10), wait_for_exit(&mut worker))
        .await
        .expect("worker refuses a held advisory lock");
    assert!(!status.success());
    let mut error = String::new();
    worker
        .0
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut error)
        .unwrap();
    assert!(error.contains("another private backup worker holds the lane"));
}

#[cfg(target_os = "linux")]
async fn wait_for_exit(worker: &mut worker::PrivateWorker) -> std::process::ExitStatus {
    loop {
        if let Some(status) = worker.0.try_wait().unwrap() {
            return status;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

#[cfg(target_os = "linux")]
async fn wait_for_ready(worker: &mut worker::PrivateWorker, marker: &std::path::Path) {
    loop {
        worker.ensure_running();
        if marker.exists() {
            assert_eq!(std::fs::read(marker).unwrap(), b"ready\n");
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}
