//! External activity change detection, bounded note composition and ordinary
//! delivery routing for linked open Checklist tickets (`CL-750`,
//! `docs/external-integrations.md` §6.3, §4.5, §2.1 #3).

pub mod compose;
pub mod delivery;
pub mod detect;
pub mod error;
pub mod model;
pub mod service;
pub mod snapshot;

pub use compose::{ComposedActivityNote, compose_multi_item_activity_note};
pub use delivery::{
    PostActivityNoteInput, PostNoteTxOutput, TicketActivityState, load_ticket_activity_state,
    post_activity_note_in_tx,
};
pub use detect::{
    SENTRY_COUNT_JUMP_MIN_MULTIPLIER, SENTRY_EVENT_JUMP_MIN_DELTA, SENTRY_USER_JUMP_MIN_DELTA,
    detect_external_activity_changes,
};
pub use error::ActivityError;
pub use model::{
    ActivityDeliveryRecord, ActivityDetectionInput, ActivityOutcome, ActivitySkipReason,
    CountDelta, CountJump, ExternalActivityChanges, LabelChanges, PostedActivityNote,
    PriorExternalSnapshot, ProcessItemActivityRequest, ProcessTicketActivityRequest, StateChange,
    TicketActivityItemInput,
};
pub use service::IntegrationActivityService;
pub use snapshot::{
    ExternalSnapshotDocument, NoopSnapshotStore, PgDetailsSnapshotStore, PreparedSnapshotTarget,
    SNAPSHOT_FILENAME, SkippedSnapshotAttachment, SnapshotAttachmentStore, SnapshotFuture,
    SnapshotObjectLocator, SnapshotObjectWrite, SnapshotWriteRequest, StoredSnapshotAttachment,
    compute_content_sha256, parse_prior_snapshot, serialize_snapshot_bounded,
};
