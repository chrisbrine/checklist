//! Media authoring paths for the store and existing callers.

pub use checklist_store_media_authoring::{
    ATTENTION, CANDIDATE, CONTEXT, DEFINITION, Fault, ITEM, MANIFEST, METHODS, Method, ROUND,
    Record, SUGGESTION, ShapeInput, TARGET, TYPE, build_manifest, get_record, insert_record,
    replace_head, target_preview, target_shape,
};

pub(crate) use checklist_store_media_authoring::{Admission, execute};

pub(crate) mod lists {
    pub(crate) use checklist_store_media_authoring::lists::{PageAccess, SnapshotStorage};
}

pub(crate) mod reads {
    pub(crate) use checklist_store_media_authoring::reads::read;
}

pub(crate) mod records {
    pub(crate) use checklist_store_admission::body_for_storage;
}

pub(crate) use checklist_store_media_service::media_authoring::binding;
