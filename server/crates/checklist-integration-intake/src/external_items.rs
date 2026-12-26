//! Agent-facing `external_item_get`, `external_item_link`, and `external_item_unlink`
//! service handlers (`docs/external-integrations.md` §§1.5, 4.5, 7.2–7.3, `CL-755`).

mod get;
mod get_lookup;
mod get_view;
mod link;
mod link_payload;
mod types;
mod unlink;

use crate::error::IntakeError;
use crate::service::IntegrationIntakeService;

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

    /// Attach an existing live Checklist ticket to an external item, refusing items already
    /// linked to another live ticket (`INTEGRATION_ITEM_ALREADY_LINKED`) and recording history.
    pub async fn external_item_link(
        &self,
        req: &ExternalItemLinkRequest,
    ) -> Result<ExternalItemLinkResult, IntakeError> {
        link::run_link(self, req).await
    }

    /// Unlink an external item from its Checklist ticket, recording history, canceling any
    /// pending outbox actions for that item, and preserving the `external_items` record.
    pub async fn external_item_unlink(
        &self,
        req: &ExternalItemUnlinkRequest,
    ) -> Result<ExternalItemUnlinkResult, IntakeError> {
        unlink::run_unlink(self, req).await
    }
}
