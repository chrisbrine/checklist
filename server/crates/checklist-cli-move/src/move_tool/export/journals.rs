mod media;
mod operations;

use super::{Result, projection::parse, refusal, scoped};
use serde_json::Value;

pub(super) use media::MediaGate;
pub(super) use operations::{OperationEvidence, operation_evidence};

pub(super) const KEPT: &str = "media-round-deletion-kept:";

#[derive(Clone, Copy)]
pub(super) enum Metadata {
    Json,
    Text,
    Ordinal,
    Presence,
    Excluded,
}

pub(super) fn metadata_family(key: &str) -> Result<(&str, Metadata)> {
    let name = key
        .split_once(':')
        .map(|(namespace, _)| &key[..namespace.len() + 1])
        .unwrap_or(key);
    if key == name && name.ends_with(':') {
        return Err(scoped("metadata", key, "empty namespace identifier"));
    }
    let disposition = metadata_disposition(name).ok_or_else(|| {
        let reason = if matches!(
            name,
            "media-round-deletion-graph:"
                | "media-round-deletion-history:"
                | "media-round-deletion-member:"
                | "media-round-deletion-successor:"
        ) {
            "unfinished media-round deletion or history journal"
        } else {
            "unrecognized namespace"
        };
        scoped("metadata", key, reason)
    })?;
    Ok((name, disposition))
}

fn metadata_disposition(name: &str) -> Option<Metadata> {
    use Metadata::{Excluded, Json, Ordinal, Presence, Text};
    Some(match name {
        "incarnation" | "command-operation-purge-epoch" | "command-operation-purge-epoch:" => Text,
        "ticket-cleanup-backup-seen:" | "triage-note-cutover:" => Ordinal,
        "ticket-cleanup-copy-retry-seen:" => Presence,
        "cursor_seal_key"
        | "ticket-cleanup-byte-project"
        | "ticket-cleanup-byte-cursor:"
        | "ticket-cleanup-cursor:"
        | "ticket-cleanup-next:"
        | "ticket-cleanup-sweep-next:"
        | "work-health-relay:"
        | "backup-receipts-v5-vacuum"
        | "done-evidence-backup-attempt"
        | "backup-automatic-prune-due"
        | "managed-capture-paths-v3" => Excluded,
        "store_identity"
        | "schema_migrations"
        | "preupgrade_snapshot"
        | "restore_receipt"
        | "checklist-orchestrator-designation"
        | "command-operation:"
        | "command_retention_marks"
        | "storage-command:"
        | "storage-managed-loss:"
        | "storage-copy-usage:"
        | "storage-last-verified-backup"
        | "storage-last-verified-rehearsal"
        | "storage-backup-capacity-attention"
        | "storage-backup-missing-attachment-attention"
        | "backup-generation:"
        | "backup-historical-catalog:"
        | "backup-protected-history"
        | "backup-retention-settings"
        | "backup-automatic-prune-pending"
        | "backup-automatic-prune-last"
        | "backup-automatic-prune-fenced:"
        | "backup-prune-intent:"
        | "backup-pruned:"
        | "done-evidence-backup-status"
        | "ticket-cleanup-planning:"
        | "ticket-cleanup-pass-results:"
        | "ticket-cleanup-preparation:"
        | "ticket-cleanup-retries:"
        | "ticket-cleanup-removal-fence:"
        | KEPT => Json,
        "ticket-cleanup-first:" => Text,
        _ => return None,
    })
}

pub(super) fn metadata_value(raw: Option<&str>, disposition: Metadata) -> Result<Value> {
    if matches!(disposition, Metadata::Excluded | Metadata::Presence) {
        return Ok(if matches!(disposition, Metadata::Presence) {
            true.into()
        } else {
            Value::Null
        });
    }
    let raw = raw.ok_or_else(|| refusal("missing recognized metadata value"))?;
    match disposition {
        Metadata::Json => parse(raw),
        Metadata::Text => Ok(raw.into()),
        Metadata::Ordinal => Ok(raw
            .parse::<i64>()
            .map_err(|_| refusal("invalid metadata ordinal"))?
            .to_string()
            .into()),
        Metadata::Presence | Metadata::Excluded => unreachable!(),
    }
}

fn required<'a>(value: &'a Value, field: &str) -> Result<&'a str> {
    value[field]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| refusal(format!("missing {field}")))
}
