//! Archive policy and the retention command surface.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Preset {
    CleanLargeManagedOnArchive,
    KeepOriginals,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ArchivePolicy {
    pub preset: Preset,
    pub large_original_bytes: i64,
    pub retained_budget_bytes: i64,
}

impl Default for ArchivePolicy {
    fn default() -> Self {
        Self {
            preset: Preset::CleanLargeManagedOnArchive,
            large_original_bytes: 20 * 1024 * 1024,
            retained_budget_bytes: 50 * 1024 * 1024,
        }
    }
}

impl ArchivePolicy {
    pub fn is_valid(self) -> bool {
        self.large_original_bytes > 0 && self.retained_budget_bytes >= 0
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ClosedPolicy {
    pub closed_days: i32,
    pub closed_purge_enabled: bool,
    pub done_evidence_enabled: bool,
}

impl Default for ClosedPolicy {
    fn default() -> Self {
        Self {
            closed_days: 15,
            closed_purge_enabled: true,
            done_evidence_enabled: true,
        }
    }
}

impl ClosedPolicy {
    pub fn is_valid(self) -> bool {
        (1..=36500).contains(&self.closed_days)
    }
}

/// Facts represent available managed originals only. The caller is responsible
/// for proving ownership, exact version and protection.
pub struct Original<'a> {
    pub id: &'a str,
    pub bytes: i64,
    pub held: bool,
}

pub struct Selection<'a> {
    pub ids: Vec<&'a str>,
    pub selected_bytes: i64,
    pub retained_bytes: i64,
    pub held_bytes: i64,
    pub budget_excess_bytes: i64,
}

pub fn select(policy: ArchivePolicy, mut originals: Vec<Original<'_>>) -> Option<Selection<'_>> {
    let mut observed = BTreeSet::new();
    if !policy.is_valid()
        || originals
            .iter()
            .any(|item| item.bytes < 0 || !observed.insert(item.id))
    {
        return None;
    }
    let total = originals
        .iter()
        .try_fold(0_i64, |sum, item| sum.checked_add(item.bytes))?;
    let mut retained = total;
    let mut held = 0;
    let mut ids = Vec::new();
    originals.sort_unstable_by(|a, b| b.bytes.cmp(&a.bytes).then(a.id.cmp(b.id)));
    for item in originals {
        if item.held {
            held += item.bytes;
            continue;
        }
        if policy.preset == Preset::CleanLargeManagedOnArchive
            && (item.bytes >= policy.large_original_bytes
                || (retained > policy.retained_budget_bytes && item.bytes > 0))
        {
            retained -= item.bytes;
            ids.push(item.id);
        }
    }
    Some(Selection {
        ids,
        selected_bytes: total - retained,
        retained_bytes: retained,
        held_bytes: held,
        budget_excess_bytes: (retained - policy.retained_budget_bytes).max(0),
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Method {
    PurgePreview,
    Purge,
    ArchivePreview,
    ArchiveWithCleanup,
    ArchiveSettings,
    CleanupList,
    CleanupGet,
    CleanupCancel,
    CleanupRetry,
    CleanupReceipts,
}

impl Method {
    pub const fn name(self) -> &'static str {
        match self {
            Self::PurgePreview => "task_purge_preview",
            Self::Purge => "task_purge",
            Self::ArchivePreview => "attachment_cleanup_preview",
            Self::ArchiveWithCleanup => "task_archive",
            Self::ArchiveSettings => "archive_storage_settings",
            Self::CleanupList => "cleanup_job_list",
            Self::CleanupGet => "cleanup_job_get",
            Self::CleanupCancel => "cleanup_job_cancel",
            Self::CleanupRetry => "cleanup_job_retry",
            Self::CleanupReceipts => "ticket_cleanup_receipts",
        }
    }

    pub const fn owner_only(self) -> bool {
        matches!(self, Self::PurgePreview | Self::Purge)
    }

    pub const fn queued(self) -> bool {
        matches!(
            self,
            Self::PurgePreview | Self::Purge | Self::ArchivePreview | Self::ArchiveWithCleanup
        )
    }

    pub const fn read(self) -> bool {
        matches!(
            self,
            Self::CleanupList | Self::CleanupGet | Self::CleanupReceipts
        )
    }
}
