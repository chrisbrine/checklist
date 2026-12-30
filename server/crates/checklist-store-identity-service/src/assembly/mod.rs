mod bound_receipt;
pub mod compatibility;
mod compatibility_reads;
pub mod keys;
mod messages;
pub mod process_identity;
mod receipts;
pub mod review_report;
pub mod source_archives;
pub mod workflow;

use authorization::{agent_scope, check_agent_project, grants};
use checklist_domain::identity::{Audience, Permission};
use checklist_store_admission::Access;
use checklist_store_admission::authority::designated_request_method;
use checklist_store_admission::receipt_projection::{
    deletion_wait, lock_receipt_removal, project_purge_receipt,
};
pub use checklist_store_admission::{
    AddressLocator as ReceiptLocator, BoundReceiptError, BoundReceiptQuery, BoundReceiptRead,
    CommandAddress as ReceiptAddress,
};
use checklist_store_core::{AuthError, Error};
use checklist_store_identity::CredentialIdentity;
pub use checklist_store_identity_access::assembly::{
    AgentAction, AgentScope, ReadContext, attachment_sources, audience, authorization, caller,
    file_scopes, live_actions, mcp_auth, reenrollment, session_views,
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

/// Wrapper extending `ReadContext` with service-layer receipt, archive and compatibility reads.
pub struct ServiceRead<'a>(pub ReadContext<'a>);

impl<'a> std::ops::Deref for ServiceRead<'a> {
    type Target = ReadContext<'a>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
