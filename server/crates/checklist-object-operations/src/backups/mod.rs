//! Exact object and encrypted file storage used by recovery and import.
mod bytes;
mod root;

use crate::StorageError as Error;

pub use bytes::{ExactStorage, FileProof, StoredObject};
pub use root::{
    CloneOutcome, DEFAULT_BACKUP_AGE_IDENTITY_FILE, DEFAULT_BACKUP_ROOT, evict_page_cache,
    publish_recovery_ready, take_recovery_root,
};
