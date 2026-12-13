//! Arguments that archive commands need, checked before any record is loaded
//! so a call without one is refused as input rather than by that lookup.

use super::{failure, revision_given};
use checklist_domain::retention_records::ArchivePolicy;
use checklist_store_core::Error;
use checklist_store_projects::Fault;
use serde_json::Value;

/// The archive storage policy to save, once the settings revision is given.
pub(super) fn settings_policy(args: &Value) -> Result<ArchivePolicy, Fault> {
    let policy: ArchivePolicy = serde_json::from_value(args["archive_storage"].clone())
        .map_err(|_| failure("INVALID_INPUT"))?;
    if !policy.is_valid() {
        return Err(failure("INVALID_INPUT"));
    }
    checklist_store_projects::require_arguments(args, &["settings_revision"])?;
    Ok(policy)
}

/// The cleanup job to cancel or retry, once its revision is given.
pub(super) fn cleanup_job(args: &Value) -> Result<&str, Fault> {
    let id = args["cleanup_job_id"].as_str().ok_or(Error::InvalidInput)?;
    revision_given(args)?;
    Ok(id)
}
