mod archive;
mod attachment;
#[path = "../object_retention/backup_identity.rs"]
mod backup_identity;
mod clear_schedule;
mod imports;
mod projection;
mod reauth;
mod restore;
mod retention;
mod service;
mod worker;

use super::tickets::{queued_ticket, seed_project};
use super::upload::{app_transfer, operation_result, publish_upload, signed_at, upload};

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

// Keep the libtest selectors stable while the scenario steps live in smaller modules.
macro_rules! storage_cases {
    ($($(#[cfg($condition:meta)])* $module:ident::$name:ident => $reason:literal),+ $(,)?) => {
        $(
            $(#[cfg($condition)])*
            #[tokio::test]
            #[cfg_attr(not(feature = "assembled-3i"), ignore = $reason)]
            async fn $name() {
                $module::$name().await;
            }
        )+
    };
}

storage_cases! {
    service::rust_client_requires_the_configured_ca_and_certificate_name =>
        "requires the assembled TLS endpoint",
    service::bootstrap_service_identity_and_installation_backup_retention =>
        "requires assembled service metadata and owner routes",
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
    #[cfg(target_os = "linux")]
    worker::recovery_descriptor_publishes_ready_only_after_lock_verification =>
        "requires the recovery process and the gate runner's marker tmpfs",
    retention::signed_keep_count_prunes_the_old_verified_generation_only =>
        "requires signed backup commands, the private worker and PostgreSQL 19 tools",
    reauth::signed_owner_reauth_replaces_family_and_refuses_replay =>
        "requires assembled owner reauthentication",
    clear_schedule::clear_schedule_pages_stay_frozen_and_signed_apply_rechecks_current_state =>
        "requires signed clear schedules and assembled cleanup dispatch",
}
