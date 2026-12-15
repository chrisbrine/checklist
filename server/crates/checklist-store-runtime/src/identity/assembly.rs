//! Snapshot authority shared by the production registry and stream.

mod activity;
mod communication;
mod workflow_reads;
pub use activity::ActivityAuthority;
pub use checklist_store_identity_access::CompatibilityRequest;

use super::{AuthError, IdentityService, Subject};
use crate::{
    Error, Store,
    activity::{ActivityRequest, Coverage, CursorKey},
    base::Lane,
    projects::{ReadError, ResourceView},
};
use checklist_domain::identity::Audience;
pub(super) use checklist_store_identity_access::bound_grants as grants;
use checklist_store_identity_service::assembly::live_actions;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::sync::Arc;

pub(super) fn audience(access: &str) -> Result<Audience, AuthError> {
    checklist_store_identity_service::assembly::audience(access)
}
impl IdentityService {
    pub async fn mcp_response_coverage(
        &self,
        access: &str,
        observation: bool,
    ) -> Result<impl Eq + Send + Sync + use<>, AuthError> {
        self.access.mcp_response_coverage(access, observation).await
    }
}

pub enum CommunicationRead<'a> {
    Inbox(Option<&'a str>),
    Deliveries {
        project: &'a str,
        message: &'a str,
        task: Option<&'a str>,
        triage: Option<&'a str>,
    },
    Request {
        project: &'a str,
        request: &'a str,
    },
    Received(crate::communication::ReceivedQuery<'a>),
}

pub enum CommunicationProjection {
    Json(Value),
    Raw(Box<serde_json::value::RawValue>),
    View(ResourceView),
}

pub use checklist_store_identity_service::assembly::{
    BoundReceiptQuery, ReceiptAddress, ReceiptLocator, attachment_sources::ApprovalAttachment,
};
