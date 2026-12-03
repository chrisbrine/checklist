//! The submit, claim, context and verdict commands share the store's source
//! record loader. These checks also cover batch members through that loader.

pub use checklist_store::source_capture::{
    ArchiveHold, VerifiedArchive, hold_record, load_record, validate_submission,
};
