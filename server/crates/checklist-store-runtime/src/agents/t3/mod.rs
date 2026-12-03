//! Owner and machine refusals for T3 actions disabled in this release.

mod binding;
mod host;

pub use checklist_store_agent_service::agents::t3::{ApprovedBinding, Binding, ticket_hint};
pub use checklist_store_agent_service::agents::t3::{
    HostObservation, HostOutcome, LeaseAddress, LeaseRequest, Reason,
};

use crate::{
    admission::Receipt,
    identity::{IdentityService, Mutation},
    projects::ReadError,
};
use checklist_domain::identity::Origin;
use serde_json::Value;
use std::sync::Arc;

pub use checklist_store_agent_service::agents::t3::METHOD;

#[derive(Clone)]
pub struct T3 {
    identity: Arc<IdentityService>,
}

impl T3 {
    pub fn new(identity: Arc<IdentityService>, _origin: Option<Origin>) -> Self {
        Self { identity }
    }

    pub async fn start(
        &self,
        access: &str,
        project: &str,
        _args: &Value,
        _mutation: Mutation<'_>,
    ) -> Result<Receipt, ReadError> {
        let (db, _) = super::owner_snapshot(self.identity.clone(), access, Some(project)).await?;
        db.commit().await?;
        Err(checklist_store_agent_service::agents::t3::start_unavailable())
    }
}
