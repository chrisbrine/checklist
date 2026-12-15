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
        let (mut tx, subject) = self.snapshot(access, Audience::Agent, observation).await?;
        let projects = live_actions::live_agent_actions_all(&mut tx, subject.issuer_id()).await?;
        let designation = crate::communication::current_designation(&mut tx, &subject)
            .await
            .map_err(|error| match error {
                ReadError::Auth(error) => error,
                ReadError::Rule(..) => Error::Unauthorized.into(),
            })?
            .map(|value| (value.id, value.home_project, value.generation));
        tx.commit().await?;
        Ok((
            subject.issuer_id().to_owned(),
            subject.principal().to_owned(),
            subject.generation(),
            subject.authority_epoch(),
            projects,
            designation,
        ))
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
