//! Provider-neutral external item intake service (`docs/external-integrations.md` §§4–5, `CL-748`).
//!
//! Turns each newly retrieved external item into exactly one Checklist Draft ticket holding all
//! source data, bounded attachments and `external-snapshot.json`, lazily creating/restoring the
//! destination Epic, per-provider plan Triage and `source:<provider>` tag atomically inside one
//! PostgreSQL transaction under `project_work_fences`.

mod assemble;
mod attachments;
mod cross_refs;
mod error;
pub mod external_items;
mod fetcher;
mod persist;
mod service;
mod types;

pub use assemble::{assemble_draft_brief, compute_item_content_sha256, map_item_for_intake};
pub use attachments::{
    AttachmentStager, MemoryAttachmentStager, SNAPSHOT_FILENAME, build_inline_snapshot_summary,
    build_snapshot_json, download_and_stage_attachments,
};
pub use cross_refs::{
    CrossRefCandidate, MatchedCrossRef, find_cross_source_matches,
    load_project_cross_ref_candidates,
};
pub use error::IntakeError;
pub use external_items::{
    EXTERNAL_ITEM_GET_MAX_BYTES, ExternalItemAttachmentRefView, ExternalItemGetRequest,
    ExternalItemGetResult, ExternalItemLinkRequest, ExternalItemLinkResult, ExternalItemLiveView,
    ExternalItemUnlinkRequest, ExternalItemUnlinkResult, SnapshotReader,
};
pub use fetcher::{
    EdgeClientFetcher, EdgeItemFetcher, FetchLinkContext, IntakeFuture, IssueSourceFetcher,
    build_edge_credential,
};
pub use persist::{commit_prepared_atomic, commit_prepared_in_tx};
pub use service::IntegrationIntakeService;
pub use types::{
    DownloadedAttachmentBytes, IntakeTxCommit, PreparedDownloadTarget, PreparedIntakeItem,
    SkippedAttachment, StagedAttachment, StagedObjectRef,
};
