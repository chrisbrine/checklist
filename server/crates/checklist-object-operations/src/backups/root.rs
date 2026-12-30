use super::Error;
use checklist_object_backup_root::Error as RootError;
use std::os::fd::OwnedFd;

pub(super) use checklist_object_backup_root::BackupRoot;
pub use checklist_object_backup_root::{
    CloneOutcome, DEFAULT_BACKUP_AGE_IDENTITY_FILE, DEFAULT_BACKUP_ROOT, evict_page_cache,
};

type Res<T> = Result<T, Error>;

impl From<RootError> for Error {
    fn from(error: RootError) -> Self {
        match error {
            RootError::Forbidden => Self::Forbidden,
            RootError::Missing => Self::Missing,
            RootError::Changed => Self::Changed,
            RootError::Unproved => Self::Unproved,
            RootError::CaptureSourceMissing(id) => Self::CaptureSourceMissing(id),
        }
    }
}

/// Take Fleet's inherited root descriptor before starting the runtime.
///
/// # Safety
/// The caller must own the inherited descriptor and call this at most once,
/// before starting threads or opening any other descriptors.
pub unsafe fn take_recovery_root() -> Res<OwnedFd> {
    Ok(unsafe { checklist_object_backup_root::take_recovery_root() }?)
}

/// Publish Fleet's marker only after the worker has initialized and verified its locks.
pub async fn publish_recovery_ready() -> Res<()> {
    Ok(checklist_object_backup_root::publish_recovery_ready().await?)
}

#[cfg(test)]
mod tests;
