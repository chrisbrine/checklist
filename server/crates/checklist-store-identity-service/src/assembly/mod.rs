mod activity_authorization;
pub mod attachment_sources;
pub mod authorization;
mod bound_receipt;
pub mod compatibility;
mod compatibility_reads;
pub mod file_scopes;
pub mod keys;
pub mod live_actions;
pub mod mcp_auth;
mod messages;
mod projection;
mod receipts;
pub mod reenrollment;
pub mod session_views;
pub mod source_archives;
pub mod workflow;

pub use authorization::{AgentAction, AgentScope};
use authorization::{agent_scope, check_agent_project, grants};
pub use bound_receipt::{BoundReceiptError, BoundReceiptQuery, BoundReceiptRead};
use checklist_domain::identity::{Audience, Permission};
use checklist_store_admission::authority::designated_request_method;
use checklist_store_admission::{Access, Caller};
use checklist_store_core::{AuthError, Error, Primary};
use checklist_store_identity::{CredentialIdentity, CredentialsStore};
use projection::{deletion_wait, lock_receipt_removal, project_purge_receipt};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

pub struct ReadContext<'a> {
    pub primary: &'a Primary,
    pub credentials: &'a CredentialsStore,
}

fn caller(subject: &CredentialIdentity) -> Caller<'_> {
    Caller::Issuer {
        principal: &subject.principal,
        id: &subject.id,
        generation: subject.generation,
        authority_epoch: subject.epoch,
        kind: if subject.audience == Audience::Owner {
            checklist_store_admission::IssuerKind::OwnerDevice
        } else {
            checklist_store_admission::IssuerKind::AgentSession
        },
    }
}

impl ReadContext<'_> {
    async fn scoped_snapshot(
        &self,
        access: &str,
        audience: Audience,
    ) -> Result<
        (
            sqlx::Transaction<'static, sqlx::Postgres>,
            CredentialIdentity,
        ),
        AuthError,
    > {
        let (mut tx, state) = self
            .primary
            .begin(checklist_store_core::Lane::Snapshot)
            .await?;
        let subject = self
            .credentials
            .check_access(&mut tx, access, audience, state.authority_epoch)
            .await?;
        Ok((tx, subject))
    }
}

pub fn audience(access: &str) -> Result<Audience, AuthError> {
    if access.starts_with("owner.access.") {
        Ok(Audience::Owner)
    } else if access.starts_with("agent.access.") {
        Ok(Audience::Agent)
    } else {
        Err(AuthError::Unauthenticated)
    }
}

#[derive(Clone, Copy)]
pub enum ReceiptLocator {
    Command(checklist_store_admission::CommandId),
    Operation(Uuid),
}

#[derive(Clone, sqlx::FromRow)]
pub struct ReceiptAddress {
    pub method: String,
    pub project: Option<String>,
    pub command_id: String,
    pub operation_id: Option<Uuid>,
}

pub mod review_report;
