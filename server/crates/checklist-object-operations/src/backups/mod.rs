//! Exact object and encrypted file storage used by recovery and import.

mod bytes;
mod root;

use crate::StorageError as Error;

pub use bytes::{ExactStorage, FileProof, StoredObject, read_proof};
pub use root::{
    DEFAULT_BACKUP_AGE_IDENTITY_FILE, DEFAULT_BACKUP_ROOT, publish_recovery_ready,
    take_recovery_root,
};
