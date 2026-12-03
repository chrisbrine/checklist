//! Owner and machine refusals for T3 actions disabled in this release.

mod binding;
mod host;

pub use binding::{ApprovedBinding, Binding, ticket_hint};
pub use host::{HostObservation, HostOutcome, LeaseAddress, LeaseRequest, Reason};

use crate::{
    admission::Receipt,
    identity::{IdentityService, Mutation},
    projects::ReadError,
};
use checklist_domain::identity::{Origin, identifier_valid};
use serde_json::{Value, json};
use std::sync::Arc;

pub const METHOD: &str = "t3_thread_start";
const START_UNAVAILABLE: &str = "T3_START_UNAVAILABLE";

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
        Err(ReadError::Rule(START_UNAVAILABLE, json!({})))
    }
}

fn option_value(id: &str) -> bool {
    identifier_valid(id) && id == id.trim() && !id.starts_with('-')
}

fn path_segment(id: &str) -> bool {
    (1..=200).contains(&id.len())
        && !matches!(id, "." | "..")
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}
