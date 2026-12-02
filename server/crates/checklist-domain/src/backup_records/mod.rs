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

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub newest_count: i32,
    pub daily_days: i32,
}

impl Rule {
    pub const PROPOSED: Self = Self {
        newest_count: 5,
        daily_days: 7,
    };

    pub fn valid(self) -> bool {
        (1..=1000).contains(&self.newest_count) && (0..=366).contains(&self.daily_days)
    }

    pub fn stated(value: &str) -> Option<Self> {
        fn count(text: &str) -> Option<i32> {
            if text.starts_with('0') || !text.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            text.parse().ok()
        }
        let (newest, rest) = value
            .trim()
            .strip_prefix("Newest ")?
            .split_once(", plus one per day for ")?;
        let (days, unit) = rest.split_once(' ')?;
        let ending = unit
            .strip_prefix("days")
            .or_else(|| unit.strip_prefix("day"))?;
        if !ending.is_empty() {
            let note = ending.strip_prefix(" (")?.strip_suffix(')')?;
            if note.contains(['(', ')', '\n']) {
                return None;
            }
        }
        let rule = Self {
            newest_count: count(newest)?,
            daily_days: count(days)?,
        };
        (rule.valid() && rule.daily_days > 0).then_some(rule)
    }
}
