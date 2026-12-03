//! Apply 5A's actual credential and grant checks to package 3A's fragment.

use super::{
    AgentAction, IdentityService, OwnerCommand, Subject, check_agent_project, project_generation,
};
use crate::{
    Error,
    admission::{
        Access, Authorize, Caller, OperationState, Receipt, ReceiptBody, ReceiptOutcome,
        RemovalScope, Scope, Terminal,
    },
    base::Lane,
    identity::{AuthError, Mutation},
    projects::{self, Actor, Read, ReadError, ReadState, ResourceView},
    queues::Lease,
};
use checklist_domain::identity::{Audience, Permission};
use serde_json::{Value, json};
use uuid::Uuid;

mod bound;
mod operations;
mod reads;
mod writes;

fn request_audience(access: &str) -> Result<Audience, AuthError> {
    // Token kind and scope are rechecked by authentication. Prefix only picks
    // which existing admission path verifies the token.
    if access.starts_with("owner.access.") {
        Ok(Audience::Owner)
    } else if access.starts_with("agent.access.") {
        Ok(Audience::Agent)
    } else {
        Err(AuthError::Unauthenticated)
    }
}

fn action(method: &'static str, permission: Permission) -> AgentAction {
    AgentAction {
        method,
        role: "worker",
        capability: method,
        permission,
    }
}
