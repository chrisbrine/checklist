//! Durable identity operations on the authoritative primary.

mod assembly;
mod broker;
#[cfg(feature = "difftest-fixture")]
pub mod fixture {
    use super::IdentityService;
    use checklist_store_identity::CredentialsStore;

    pub fn credentials(identity: &IdentityService) -> &CredentialsStore {
        &identity.credentials
    }
}
use checklist_store_identity::challenges;
#[path = "../media_authoring/access.rs"]
mod media_authoring_access;
mod owner;
use checklist_store_identity::pairing;
mod review_report;
mod source_archives;
pub(crate) mod workflow;

pub use assembly::{
    ActivityAuthority, ApprovalAttachment, CommunicationProjection, CommunicationRead,
    CompatibilityRequest, ReceiptAddress, ReceiptLocator,
};
pub use broker::{AgentEnroll, SetupChallenge, SetupFinish};
pub use checklist_store_identity::{
    ApprovedEnrollment, Challenge, Credentials, OperatorAuthority, PairFinish, PairStart,
    ReauthenticateFinish, RefreshFinish,
};
pub(crate) use owner::check_agent_project as require_worker_action;
pub use owner::{
    AgentAction, AgentCommand, CommandFuture, Mutation, OwnerCommand, OwnerHeaders, VerifiedOwner,
};

use crate::base::{Error, Store};
use checklist_domain::identity::Origin;
use std::sync::Arc;

pub use checklist_store_core::AuthError;

/// The token and code verifier key is purpose-specific and stays outside SQL.
pub struct IdentityService {
    pub(crate) store: Arc<Store>,
    credentials: checklist_store_identity::CredentialsStore,
    t3_origin: Option<Origin>,
    source_maintenance: Option<Arc<checklist_object_operations::backend::Maintenance>>,
    key_version: i32,
}

impl IdentityService {
    pub fn new(
        store: impl Into<Arc<Store>>,
        origin: Origin,
        verifier_key: &[u8; 32],
        key_version: i32,
    ) -> Result<(Self, OperatorAuthority), Error> {
        if key_version < 1 {
            return Err(Error::InvalidInput);
        }
        let store = store.into();
        let (credentials, authority) = checklist_store_identity::CredentialsStore::new(
            store.primary.clone(),
            origin,
            verifier_key,
            key_version,
        )?;
        Ok((
            Self {
                store,
                credentials,
                t3_origin: None,
                source_maintenance: None,
                key_version,
            },
            authority,
        ))
    }

    pub fn with_t3_origin(mut self, origin: Option<Origin>) -> Self {
        self.t3_origin = origin;
        self
    }
    pub fn t3_origin(&self) -> Option<&Origin> {
        self.t3_origin.as_ref()
    }
    pub fn with_source_maintenance(
        mut self,
        backend: Option<Arc<checklist_object_operations::backend::Maintenance>>,
    ) -> Self {
        self.source_maintenance = backend;
        self
    }

    /// Called by the control plane as soon as primary continuity becomes unproved.
    pub fn block_primary(&self) {
        self.store.block_primary();
    }

    pub(crate) fn require_operator(&self, authority: &OperatorAuthority) -> Result<(), Error> {
        self.credentials.require_operator(authority)
    }
}

pub(crate) use checklist_store_identity::{json, now, stored};

mod credential_routes;
pub use credential_routes::Subject;
