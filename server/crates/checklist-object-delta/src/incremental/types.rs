use serde::{Deserialize, Serialize};
use std::{fmt::Write as _, path::PathBuf, time::Duration};
use uuid::Uuid;

pub(crate) const WAL_CHECKPOINT_FORMAT: &str = "checklist-wal-checkpoint/1";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SealCounts {
    pub garage_reads: u64,
    pub encrypted: u64,
    pub reflinked: u64,
    pub copied: u64,
    pub reused: u64,
}

impl SealCounts {
    pub fn add(&mut self, other: Self) {
        self.garage_reads += other.garage_reads;
        self.encrypted += other.encrypted;
        self.reflinked += other.reflinked;
        self.copied += other.copied;
        self.reused += other.reused;
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PhaseTimingsMs {
    pub begin_ms: u64,
    pub freeze_ms: u64,
    pub wal_seal_ms: u64,
    pub object_seal_ms: u64,
    pub manifest_ms: u64,
    pub publish_ms: u64,
    pub total_ms: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CaptureTelemetry {
    pub storage_format: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_backup_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_lsn: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_backup_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub object_manifest_digest: Option<String>,
    pub total_objects: i64,
    pub delta_added: u64,
    pub delta_removed: u64,
    pub delta_relocated: u64,
    pub reused_objects: u64,
    pub reflinked_objects: u64,
    pub copied_objects: u64,
    pub garage_reads: u64,
    pub encrypted_objects: u64,
    pub bookkeeping_rows_written: u64,
    pub phase_ms: PhaseTimingsMs,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct WalCheckpoint {
    pub format: String,
    pub generation: Uuid,
    pub incarnation: Uuid,
    pub system_identifier: String,
    pub timeline: i64,
    pub base_backup: String,
    pub end_lsn: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub restore_point: Option<String>,
    pub event_head: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authority_epoch: Option<i64>,
    pub ledger_sha256: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub object_manifest_digest: Option<String>,
    pub wal_segment: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wal_sealed_at: Option<String>,
}

#[derive(Clone, Debug)]
pub struct WalSnapshotConfig {
    pub state_dir: PathBuf,
    pub max_wait: Duration,
}

impl WalSnapshotConfig {
    pub fn new(state_dir: PathBuf) -> Self {
        Self {
            state_dir,
            max_wait: Duration::from_secs(60),
        }
    }
}

/// Streaming SHA-256 matching Fleet's `protected_point.py` inventory digest:
/// sorted `id:sha256_hex:size\n` lines.
pub(super) struct InventoryDigest {
    ctx: ring::digest::Context,
    buf: String,
}

impl Default for InventoryDigest {
    fn default() -> Self {
        Self::new()
    }
}

impl InventoryDigest {
    pub(super) fn new() -> Self {
        Self {
            ctx: ring::digest::Context::new(&ring::digest::SHA256),
            buf: String::with_capacity(128),
        }
    }

    pub(super) fn update(&mut self, object_id: Uuid, sha256: &[u8], size: u64) {
        self.buf.clear();
        let _ = write!(self.buf, "{object_id}:");
        for byte in sha256 {
            let _ = write!(self.buf, "{byte:02x}");
        }
        let _ = writeln!(self.buf, ":{size}");
        self.ctx.update(self.buf.as_bytes());
    }

    pub(super) fn finish(self) -> [u8; 32] {
        let mut out = [0u8; 32];
        out.copy_from_slice(self.ctx.finish().as_ref());
        out
    }
}

pub(super) fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

pub(super) fn sealed_object_key(object_id: Uuid, sha256: &[u8]) -> String {
    format!("system/objects/{object_id}/{}", hex_encode(sha256))
}

pub fn is_sealed_object_key(key: &str, object_id: Uuid, sha256: &[u8]) -> bool {
    key == sealed_object_key(object_id, sha256)
}
