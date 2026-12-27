//! Agent-facing `external_item_get`, `external_item_link`, and `external_item_unlink`
//! service handlers (`docs/external-integrations.md` §§1.5, 4.5, 7.2–7.3, `CL-755`).

mod get;
mod get_lookup;
mod get_view;
mod link;
mod link_payload;
mod provider_meta;
mod sanitize;
mod snapshot_reader;
mod types;
mod unlink;

use checklist_store_events::EventDraft;
use sqlx::PgConnection;

use crate::error::IntakeError;
use crate::service::IntegrationIntakeService;

pub use link::PreparedExternalItemLink;
pub use provider_meta::sync_provider_meta_registry;
pub use sanitize::reject_raw_credentials_in_json;
pub use snapshot_reader::{ObjectPrefixReader, PgObjectSnapshotReader};
pub use types::{
    EXTERNAL_ITEM_GET_MAX_BYTES, ExternalItemAttachmentRefView, ExternalItemCoordsView,
    ExternalItemGetRequest, ExternalItemGetResult, ExternalItemLinkRequest, ExternalItemLinkResult,
    ExternalItemLiveView, ExternalItemSummaryView, ExternalItemUnlinkRequest,
    ExternalItemUnlinkResult, SnapshotReader,
};

impl IntegrationIntakeService {
    /// Read a stored external item snapshot (`refresh = false`) or fetch the latest provider
    /// state via `checklist-integration-edge` (`refresh = true`) with bounded output, creating
    /// zero notes and zero tickets (`CL-755`, §7.2–§7.3). Pass an optional `SnapshotReader` to
    /// hydrate stored `external-snapshot.json` bytes when `refresh = false`.
    pub async fn external_item_get_with_snapshot(
        &self,
        req: &ExternalItemGetRequest,
        snapshot_reader: Option<&dyn SnapshotReader>,
    ) -> Result<ExternalItemGetResult, IntakeError> {
        get::run_get(self, req, snapshot_reader).await
    }

    /// Validate and fetch any `fetch_from_edge` payload strictly outside a write transaction
    /// before entering admission (`f-tx-atomicity`, §3.3).
    pub async fn prepare_external_item_link(
        &self,
        req: &ExternalItemLinkRequest,
    ) -> Result<PreparedExternalItemLink, IntakeError> {
        link::prepare_link(self, req).await
    }

    /// Commit a prepared `external_item_link` strictly on an existing admission `&mut PgConnection`,
    /// returning the result and domain events for atomic publication.
    pub async fn external_item_link_in_tx(
        &self,
        db: &mut PgConnection,
        prepared: &PreparedExternalItemLink,
        req: &ExternalItemLinkRequest,
    ) -> Result<(ExternalItemLinkResult, Vec<EventDraft>), IntakeError> {
        link::commit_link_in_tx(db, prepared, req).await
    }

    /// Execute `external_item_unlink` strictly on an existing admission `&mut PgConnection`,
    /// returning the result and domain events for atomic publication.
    pub async fn external_item_unlink_in_tx(
        &self,
        db: &mut PgConnection,
        req: &ExternalItemUnlinkRequest,
    ) -> Result<(ExternalItemUnlinkResult, Vec<EventDraft>), IntakeError> {
        unlink::run_unlink_in_tx(db, req).await
    }
}
