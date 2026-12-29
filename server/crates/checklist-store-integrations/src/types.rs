//! Store record structs and storage-only state enums (`docs/external-integrations.md` §2.1).
//!
//! All provider-neutral domain enums (`SetupMethodKind`, `CredentialKind`, `ExternalVisibility`,
//! `StartMode`, `NormalizedExternalState`, `ExternalItemRelation`, `ExternalActionKind`,
//! `ActionReceiptState`, `IntegrationReasonCode`, `IntegrationRefusalCode`) are reused directly
//! from `checklist-integration-core` without duplication.

use checklist_integration_core::{
    CredentialKind, ExternalActionKind, ExternalActionReceipt, ExternalItemCounts,
    ExternalItemRelation, ExternalVisibility, IntegrationReasonCode, LinkCursorState,
    LinkFilterConfig, NormalizedExternalState, SetupMethodKind, StartMode,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::OffsetDateTime;
use uuid::Uuid;

/// Lifecycle state of an `integration_connections` row (§2.1 #1).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionState {
    Active,
    NeedsAttention,
    Revoked,
}

/// Encrypted blob or vault reference supplied when creating or rotating a connection (§2.1 #1).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CredentialStorage {
    Ciphertext {
        ciphertext: Vec<u8>,
        key_version: i16,
    },
    VaultSecret {
        vault_secret_name: String,
    },
}

/// Stored `checklist.integration_connections` row (metadata projection; ciphertext omitted by default).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConnectionRecord {
    pub id: String,
    pub provider_id: String,
    pub host: String,
    pub account_display: String,
    pub setup_method: SetupMethodKind,
    pub credential_kind: CredentialKind,
    pub has_ciphertext: bool,
    pub credential_key_version: Option<i16>,
    pub vault_secret_name: Option<String>,
    pub granted_scopes: Vec<String>,
    pub missing_permissions: Vec<String>,
    pub permission_summary: String,
    pub state: ConnectionState,
    pub reason_code: Option<IntegrationReasonCode>,
    pub expires_at: Option<OffsetDateTime>,
    pub last_checked_at: Option<OffsetDateTime>,
    pub revision: i64,
    pub created_at: OffsetDateTime,
    pub created_by: String,
    pub updated_at: OffsetDateTime,
    pub revoked_at: Option<OffsetDateTime>,
}

/// Epic resolution mode on an `integration_links` row (§2.1 #2, §5).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EpicMode {
    Existing,
    CreateOnFirstItem,
}

/// Operational state of an `integration_links` row (§2.1 #2).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkState {
    Active,
    PausedRestore,
    NoAccount,
}

/// Per-link health state, kept separate from account-wide connection health (§2.1 #1–#2).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkHealthState {
    Healthy,
    NeedsAttention,
}

/// Stored `checklist.integration_links` row (metadata projection; webhook ciphertext omitted).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IntegrationLinkRecord {
    pub id: String,
    pub connection_id: String,
    pub provider_id: String,
    pub host: String,
    pub external_scope: String,
    pub scope_display: String,
    pub visibility: ExternalVisibility,
    pub project_id: String,
    pub epic_mode: EpicMode,
    pub epic_id: Option<String>,
    pub epic_name_template: Option<String>,
    pub triage_id: Option<String>,
    pub filters: LinkFilterConfig,
    pub start_mode: StartMode,
    pub start_mode_locked: bool,
    pub initial_cutoff_at: Option<OffsetDateTime>,
    pub write_back_config: Value,
    pub activity_notes_enabled: bool,
    pub per_run_cap: i32,
    pub has_webhook_secret: bool,
    pub state: LinkState,
    pub health_state: LinkHealthState,
    pub last_error_code: Option<IntegrationReasonCode>,
    pub cursor_state: LinkCursorState,
    pub last_run_summary: Option<Value>,
    pub revision: i64,
    pub created_at: OffsetDateTime,
    pub created_by: String,
    pub updated_at: OffsetDateTime,
    pub removed_at: Option<OffsetDateTime>,
}

/// Disposition of a `checklist.external_items` row (§2.1 #3).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalItemDisposition {
    Imported,
    Linked,
    SkippedClosed,
    SkippedOnlyNew,
    TombstonePurged,
    Unlinked,
    ResolvedThenRegressed,
}

/// Canonical unique identity of a retrieved external item generation (§2.1 #3).
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct ExternalItemIdentity {
    pub provider_id: String,
    pub host: String,
    pub external_scope: String,
    pub external_id: String,
    pub regression_generation: i32,
}

/// Stored `checklist.external_items` row (§2.1 #3).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExternalItemRecord {
    pub id: String,
    pub identity: ExternalItemIdentity,
    pub external_key: String,
    pub short_ref: String,
    pub url: String,
    pub project_id: String,
    pub link_id: Option<String>,
    pub task_id: Option<String>,
    pub relation_kind: ExternalItemRelation,
    pub disposition: ExternalItemDisposition,
    pub normalized_state: NormalizedExternalState,
    pub state_label: String,
    pub visibility: ExternalVisibility,
    pub counts: Option<ExternalItemCounts>,
    pub first_retrieved_at: OffsetDateTime,
    pub last_external_updated_at: Option<OffsetDateTime>,
    pub observed_at: OffsetDateTime,
    pub content_sha256: [u8; 32],
    pub snapshot_attachment_id: Option<String>,
    pub checklist_resolved_at: Option<OffsetDateTime>,
    pub checklist_closed_by_action_id: Option<String>,
    pub latest_activity_summary: Option<String>,
    pub last_error_code: Option<IntegrationReasonCode>,
    pub created_at: OffsetDateTime,
    pub updated_at: OffsetDateTime,
}

/// Ticket lifecycle event that enqueued an outbox action (§2.1 #4, §6.1).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionTriggerEvent {
    Done,
    Cancel,
    Reopen,
}

/// Lifecycle state of an `integration_actions` outbox row (§2.1 #4).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionOutboxState {
    Pending,
    Leased,
    Applied,
    Skipped,
    Failed,
    CanceledDisconnect,
}

/// Stored `checklist.integration_actions` outbox row (§2.1 #4).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IntegrationActionRecord {
    pub id: String,
    pub project_id: String,
    pub task_id: String,
    pub external_item_id: String,
    pub link_id: String,
    pub connection_id: String,
    pub trigger_event: ActionTriggerEvent,
    pub action_kind: ExternalActionKind,
    pub idempotency_marker: String,
    pub comment_body: String,
    pub commit_sha: Option<String>,
    pub state: ActionOutboxState,
    pub attempts: i32,
    pub max_attempts: i32,
    pub due_at: OffsetDateTime,
    pub lease_owner: Option<String>,
    pub lease_expires_at: Option<OffsetDateTime>,
    pub last_error_code: Option<IntegrationReasonCode>,
    pub receipt: Option<ExternalActionReceipt>,
    pub created_at: OffsetDateTime,
    pub updated_at: OffsetDateTime,
    pub completed_at: Option<OffsetDateTime>,
}

/// Scope kind of a check run or observer operation (§2.1 #5, §3.2).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckRunScopeKind {
    Global,
    Project,
}

/// Trigger source of a check run (§2.1 #5).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckRunTrigger {
    Schedule,
    Agent,
    Owner,
    WebhookNudge,
}

/// Lifecycle state of a check run (§2.1 #5).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckRunState {
    Queued,
    Waiting,
    Running,
    Succeeded,
    Failed,
}

/// Why a check run yielded to maintenance or backup capture (§2.1 #5, §3.3 #3).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckRunWaitReason {
    BackupCapture,
    WriteAdmissionClosed,
    Quiescence,
}

/// Aggregate check-run counts stored in `integration_check_runs.counts` (§2.1 #5).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct CheckRunCounts {
    pub new: u64,
    pub skipped: u64,
    pub carried_over: u64,
    pub failed: u64,
}

/// Per-link summary item stored in `integration_check_runs.per_link_results` (§2.1 #5, §3.2).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CheckRunLinkResult {
    pub link_id: String,
    pub project_id: String,
    pub provider_id: String,
    pub external_scope: String,
    pub new: u64,
    pub skipped: u64,
    pub carried_over: u64,
    pub failed: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<IntegrationReasonCode>,
}

/// Stored `checklist.integration_check_runs` row (§2.1 #5).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CheckRunRecord {
    pub id: String,
    pub scope_kind: CheckRunScopeKind,
    pub project_id: Option<String>,
    pub trigger: CheckRunTrigger,
    pub triggered_by: String,
    pub state: CheckRunState,
    pub wait_reason: Option<CheckRunWaitReason>,
    pub links_total: i32,
    pub links_done: i32,
    pub current_scope: Option<String>,
    pub counts: CheckRunCounts,
    pub per_link_results: Vec<CheckRunLinkResult>,
    pub started_at: Option<OffsetDateTime>,
    pub finished_at: Option<OffsetDateTime>,
    pub created_at: OffsetDateTime,
}

/// Stored `checklist.integration_check_run_observers` row (§2.1 #5).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CheckRunObserverRecord {
    pub run_id: String,
    pub operation_id: Uuid,
    pub scope_kind: CheckRunScopeKind,
    pub project_id: Option<String>,
    pub joined: bool,
    pub created_at: OffsetDateTime,
}

/// Installation integration schedule settings (§2.1 #6, §3.1).
#[derive(Clone, Copy, Debug, PartialEq, sqlx::FromRow)]
pub struct InstallationIntegrationSettings {
    pub check_interval_hours: Option<f64>,
    pub settings_revision: i64,
}

impl InstallationIntegrationSettings {
    pub const HOURS: std::ops::RangeInclusive<f64> = 0.1..=720.0;

    pub const FAILED_AUTO_CHECK_RETRY_SECONDS: i64 = 3_600;
}

impl CheckRunRecord {
    /// Shared by the scheduler, diagnostics, and both status projections.
    pub fn next_automatic_check(&self, hours: f64) -> OffsetDateTime {
        let start = self.started_at.unwrap_or(self.created_at);
        if self.state == CheckRunState::Failed && self.trigger == CheckRunTrigger::Schedule {
            let retry = InstallationIntegrationSettings::FAILED_AUTO_CHECK_RETRY_SECONDS;
            self.finished_at.unwrap_or(start) + time::Duration::seconds(retry)
        } else {
            start + time::Duration::seconds_f64(hours * 3600.0)
        }
    }
}
