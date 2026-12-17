use super::types::{CaptureTelemetry, PhaseTimingsMs, hex_encode};
use super::{DeltaFreeze, SealSummary};
use checklist_object_operations::backups::StoredObject;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaptureMetadata {
    pub incarnation: Uuid,
    pub event_head: i64,
    pub projects: Vec<String>,
    pub objects: i64,
    pub logical_bytes: i64,
    pub database: StoredObject,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_format: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_backup_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_proof_order: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_backup_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_lsn: Option<String>,
    #[serde(default)]
    delta_removed: u64,
    #[serde(default)]
    delta_relocated: u64,
    #[serde(default)]
    presealed_added: u64,
    #[serde(default)]
    pinned_unsealed: u64,
    #[serde(default)]
    pub wal_seal_ms: u64,
}

impl CaptureMetadata {
    pub fn is_incremental(&self) -> bool {
        self.storage_format.as_deref() == Some("incremental_v2")
    }

    pub fn from_freeze(
        incarnation: Uuid,
        event_head: i64,
        freeze: DeltaFreeze,
        database: StoredObject,
        (kind, base_backup_name, end_lsn, wal_seal_ms): (&str, Option<String>, Option<String>, u64),
    ) -> Self {
        Self {
            incarnation,
            event_head,
            projects: freeze.projects,
            objects: freeze.objects,
            logical_bytes: freeze.logical_bytes,
            database,
            storage_format: Some("incremental_v2".into()),
            parent_backup_id: freeze.parent_backup_id,
            parent_proof_order: freeze.parent_proof_order,
            database_kind: Some(kind.into()),
            base_backup_name,
            end_lsn,
            delta_removed: freeze.removed,
            delta_relocated: freeze.relocated,
            presealed_added: freeze.presealed_added,
            pinned_unsealed: freeze.pinned_unsealed,
            wal_seal_ms,
        }
    }

    pub fn telemetry(
        &self,
        seal: &SealSummary,
        inv_digest: [u8; 32],
        phase_ms: PhaseTimingsMs,
    ) -> CaptureTelemetry {
        let delta_added = self.presealed_added + seal.sealed_added;
        let delta_total = delta_added + self.delta_removed + self.delta_relocated;
        let inherited_reused = (self.objects as u64)
            .saturating_sub(delta_added)
            .saturating_add(seal.counts.reused);
        CaptureTelemetry {
            storage_format: self
                .storage_format
                .clone()
                .unwrap_or_else(|| "full_v1".into()),
            parent_backup_id: self.parent_backup_id.clone(),
            end_lsn: self.end_lsn.clone(),
            base_backup_name: self.base_backup_name.clone(),
            object_manifest_digest: Some(hex_encode(&inv_digest)),
            total_objects: self.objects,
            delta_added,
            delta_removed: self.delta_removed,
            delta_relocated: self.delta_relocated,
            reused_objects: inherited_reused,
            reflinked_objects: seal.counts.reflinked,
            copied_objects: seal.counts.copied,
            garage_reads: seal.counts.garage_reads,
            encrypted_objects: seal.counts.encrypted,
            bookkeeping_rows_written: delta_total,
            phase_ms,
        }
    }
}
