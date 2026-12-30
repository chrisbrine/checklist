//! Durable identity operations on the authoritative primary.

mod assembly;
pub use checklist_store_project_access::browser::{
    BrowserBody, BrowserProjection, BrowserReadSpec, BrowserResponse, browser_protocol,
};
#[cfg(feature = "difftest-fixture")]
pub mod fixture {
    use super::IdentityService;
    use checklist_store_identity::CredentialsStore;

    pub fn credentials(identity: &IdentityService) -> &CredentialsStore {
        identity.credentials()
    }
}
#[path = "../media_authoring/access.rs"]
mod media_authoring_access;
pub(crate) use checklist_store_identity_access::owner;
#[path = "../projects/access/mod.rs"]
mod projects_access;
mod review_report;
#[path = "../owner_settings_slice/worker_read.rs"]
mod settings_read;
mod source_archives;
pub(crate) mod workflow;

pub use assembly::{
    ActivityAuthority, ApprovalAttachment, BoundReceiptQuery, CommunicationProjection,
    CommunicationRead, CompatibilityRequest, ReceiptAddress, ReceiptLocator,
};
pub use checklist_store_identity::browser::{BrowserApproval, BrowserRevoke};
pub use checklist_store_identity::{
    ApprovedEnrollment, Challenge, Credentials, OperatorAuthority, PairFinish, PairStart,
    ReauthenticateFinish, RefreshFinish,
};
pub use checklist_store_identity_access::broker::{AgentEnroll, SetupChallenge, SetupFinish};
pub use checklist_store_identity_access::browser::{BrowserActivity, BrowserPeer, BrowserRequest};
pub(crate) use owner::check_agent_project as require_worker_action;
pub use owner::{
    AgentAction, AgentCommand, CommandFuture, Mutation, OwnerCommand, OwnerHeaders, VerifiedOwner,
};

use crate::base::{Error, Store};
use checklist_domain::identity::Origin;
use std::sync::Arc;

pub use checklist_store_core::AuthError;
pub use checklist_store_identity_service::assembly::process_identity::init_process_identity;

/// The token and code verifier key is purpose-specific and stays outside SQL.
pub struct IdentityService {
    pub(crate) store: Arc<Store>,
    access: checklist_store_identity_service::ServiceIdentity,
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
        let _ = init_process_identity();
        let store = store.into();
        let (access, authority) = checklist_store_identity_access::IdentityService::new(
            store.primary.clone(),
            store.admission.clone(),
            origin,
            verifier_key,
            key_version,
        )?;
        Ok((
            Self {
                store,
                access: checklist_store_identity_service::ServiceIdentity::new(Arc::new(access)),
                t3_origin: None,
                source_maintenance: None,
                key_version,
            },
            authority,
        ))
    }

    /// Store key for shared sealed `context_versions` (CL-640, CL-719).
    pub fn context_version_key(&self) -> [u8; 32] {
        checklist_store_owner_service::owner_inbox::WorkerRead::context_key(
            &self.store.admission_key,
            self.store.identity,
        )
    }

    pub async fn finish_project_setup(
        &self,
        access: &str,
        request: SetupFinish,
        host: Option<&checklist_domain::identity::MachineHost>,
    ) -> Result<serde_json::Value, AuthError> {
        checklist_store_identity_service::broker_setup::finish_project_setup(
            &self.access,
            access,
            request,
            &crate::projects::Hooks,
            host,
        )
        .await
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
        self.credentials().require_operator(authority)
    }
}

pub use checklist_store_identity_access::Subject;

impl std::ops::Deref for IdentityService {
    type Target = checklist_store_identity_service::ServiceIdentity;

    fn deref(&self) -> &Self::Target {
        &self.access
    }
}
