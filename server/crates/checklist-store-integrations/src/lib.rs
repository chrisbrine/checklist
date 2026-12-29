//! Provider-neutral PostgreSQL 19 store layer for external issue integrations
//! (`docs/external-integrations.md` §2).

pub mod actions;
mod codec;
pub mod connections;
pub mod error;
pub mod intake;
pub mod items;
pub mod links;
pub mod pending;
pub mod restore;
pub mod runs;
mod store;
pub mod types;

pub use actions::{
    ActionContextBatch, EnqueueActionInput, RETRY_BACKOFF_SECONDS, enqueue_action,
    lease_due_actions, list_ticket_actions, load_action_contexts, next_due_action_at,
    record_action_receipt, record_action_retry, renew_action_leases, retry_backoff_seconds,
};
pub use checklist_domain::protocol::dto::{
    ProviderProjectionMeta, register_provider_projection_meta, registered_provider_meta,
};
pub use checklist_integration_core::{
    CredentialKind, ExternalVisibility, LinkFilterConfig, SetupMethodKind, StartMode,
};
pub use codec::deterministic_intake_command_id;
pub use connections::{
    CreateConnectionInput, EditConnectionInput, ProviderOAuthCiphertext, RevokeConnectionOutcome,
    RotateOAuthCredentialInput, StoredCiphertextMeta, create_connection, create_connection_with_id,
    edit_connection, get_connection, get_connections_by_ids, get_oauth_client_id,
    has_eligible_active_link, list_all_connections, list_connections,
    load_connection_ciphertext_meta, load_connection_credential, load_provider_oauth_ciphertext,
    revoke_connection, rotate_connection_credential, rotate_oauth_credential,
    seed_oauth_client_id_if_absent, set_connection_health, upsert_oauth_client_id,
};
pub use error::IntegrationStoreError;
pub use intake::{
    AtomicIntakeInput, IntakeOutcome, IntakeTxResult, import_item_atomic, import_item_in_tx,
    lock_intake_order,
};
pub use items::{
    LinkExistingTicketInput, RecordSkippedItemInput, UpdateItemObservationInput,
    allocate_regression_generation, link_existing_ticket, list_ticket_external_items,
    lookup_external_item, lookup_latest_external_item, lookup_latest_external_items,
    record_item_checklist_close, record_skipped_item, unlink_external_item,
    update_item_observation,
};
pub use links::{
    CreateLinkInput, EditLinkInput, RemoveLinkOutcome, create_link, create_link_with_id, edit_link,
    get_link, list_active_links, list_all_non_removed_links, list_links_for_project,
    list_links_for_projects, load_link_webhook_secret, remove_link, set_link_health,
    set_link_webhook_secret, update_link_cursor,
};
pub use pending::{
    PendingWorkRegistration, mark_integration_work_pending, register_pending_work_flag,
    scope_integration_work_mutations,
};
pub use restore::{
    IncarnationReconcileOutcome, RestorePauseOutcome, pause_all_links_after_restore,
    reconcile_incarnation, resume_paused_links,
};
pub use runs::{
    MaintenanceSnapshot, ORPHAN_RUNNING_STALE_SECONDS, ScheduleSnapshot, StartCheckRunInput,
    StartCheckRunOutcome, finish_check_run, get_check_run, get_installation_settings,
    get_observer_by_operation, latest_check_run, latest_finished_check_run, list_active_check_runs,
    list_run_observers, load_schedule_snapshot, mark_check_run_running, mark_check_run_waiting,
    reclaim_orphaned_running_runs, reconcile_unattached_check_observers, run_maintenance_snapshot,
    save_installation_settings, start_or_join_check_run, update_check_run_progress,
};
pub use store::IntegrationStore;
pub use types::{
    ActionOutboxState, ActionTriggerEvent, CheckRunCounts, CheckRunLinkResult,
    CheckRunObserverRecord, CheckRunRecord, CheckRunScopeKind, CheckRunState, CheckRunTrigger,
    CheckRunWaitReason, ConnectionRecord, ConnectionState, CredentialStorage, EpicMode,
    ExternalItemDisposition, ExternalItemIdentity, ExternalItemRecord,
    InstallationIntegrationSettings, IntegrationActionRecord, IntegrationLinkRecord,
    LinkHealthState, LinkState,
};
