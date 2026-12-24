//! Credential-bound project resources and transfer operations.

pub mod bound_icon;
pub mod browser;
mod operations;
mod reads;
pub mod related;
pub mod transfer;
mod writes;

use checklist_domain::identity::{Audience, Origin, Permission};
use checklist_store_admission::{
    Operation, OperationState, Receipt, ReceiptBody, ReceiptOutcome, RemovalScope, Scope, Terminal,
    TransactionWork,
};
use checklist_store_core::{AuthError, Error, Lane, Primary};
use checklist_store_identity_access::{
    AgentAction, AgentCommand, CommandFuture, IdentityService, Mutation, OwnerCommand, Subject,
    VerifiedOwner,
    owner::{credential_identity, project_generation},
};
use checklist_store_identity_service::assembly::{audience as request_audience, authorization};
use checklist_store_project_service::projects::{self, ProjectHooks};
use checklist_store_projects::{Actor, Read, ReadError, ReadState, ResourceView};
use serde_json::{Value, json};
use uuid::Uuid;

pub use operations::{OperationBinding, OperationWorkerPolicy, operation_binding};

pub struct ProjectAccess<'a> {
    pub primary: &'a Primary,
    pub identity: &'a IdentityService,
    pub origin: Option<&'a Origin>,
    pub key_version: i32,
    pub hooks: &'static dyn ProjectHooks,
}

fn action(method: &'static str, permission: Permission) -> AgentAction {
    AgentAction {
        method,
        role: "worker",
        capability: method,
        permission,
    }
}
