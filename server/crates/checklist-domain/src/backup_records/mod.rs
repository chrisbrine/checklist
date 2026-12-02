//! Backup record methods and the signed restore selection.

use crate::identity::{Digest, identifier_valid};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Create,
    Pin,
    PrunePreview,
    Prune,
    IncompletePreview,
    IncompleteRetire,
    RetentionGet,
    RetentionSet,
    RetentionStatus,
    ApplyAnswer,
    RestorePreview,
    RestoreCreate,
}

impl Method {
    pub fn name(self) -> &'static str {
        match self {
            Self::Create => "backup_create",
            Self::Pin => "backup_pin",
            Self::PrunePreview => "backup_prune_preview",
            Self::Prune => "backup_prune",
            Self::IncompletePreview => "backup_incomplete_preview",
            Self::IncompleteRetire => "backup_incomplete_retire",
            Self::RetentionGet => "backup_retention_get",
            Self::RetentionSet => "backup_retention_set",
            Self::RetentionStatus => "backup_retention_status",
            Self::ApplyAnswer => "backup_retention_apply_answer",
            Self::RestorePreview => "restore_preview",
            Self::RestoreCreate => "restore_create",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RestoreSource {
    BackupId(String),
    StagedUploadId(Uuid),
}

/// The flat argument object signed by the owner. Managed identifiers and
/// opaque upload identifiers are mutually exclusive.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RestoreArguments {
    backup_id: Option<String>,
    staged_upload_id: Option<Uuid>,
    pub manifest_sha256: Option<Digest>,
}

impl RestoreArguments {
    pub fn source(&self) -> Option<RestoreSource> {
        match (&self.backup_id, self.staged_upload_id) {
            (Some(id), None) if identifier_valid(id) => Some(RestoreSource::BackupId(id.clone())),
            (None, Some(id)) if !id.is_nil() => Some(RestoreSource::StagedUploadId(id)),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RetentionSettings {
    pub backup_keep_count: i32,
}

impl RetentionSettings {
    pub fn valid(self) -> bool {
        self.backup_keep_count >= 1
    }
}
