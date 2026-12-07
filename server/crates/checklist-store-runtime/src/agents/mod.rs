//! Authenticated owner boundary for agent projections.
mod received;
pub mod t3;
use crate::{
    Error,
    activity::Coverage,
    base::Lane,
    identity::{AuthError, IdentityService},
};
use checklist_domain::identity::Audience;
use checklist_store_agent_service::agents as service;
pub use received::{received, received_body};
pub use service::ReceivedQuery;
use sqlx::{Postgres, Transaction};
use std::sync::Arc;
pub struct Snapshot<'a> {
    identity: Arc<IdentityService>,
    access: &'a str,
}
impl<'a> Snapshot<'a> {
    pub fn new(identity: Arc<IdentityService>, access: &'a str) -> Self {
        Self { identity, access }
    }
}
impl service::OwnerSnapshot for Snapshot<'_> {
    async fn snapshot(&self, project: Option<&str>) -> Result<service::ScopedSnapshot, AuthError> {
        let incarnation = self.identity.store.identity();
        let (tx, coverage) = owner_snapshot(self.identity.clone(), self.access, project).await?;
        Ok(service::ScopedSnapshot {
            tx,
            projects: coverage
                .project_ids()
                .into_iter()
                .map(str::to_owned)
                .collect(),
            binding: coverage.binding(incarnation),
        })
    }
}
async fn owner_snapshot(
    identity: Arc<IdentityService>,
    access: &str,
    project: Option<&str>,
) -> Result<(Transaction<'static, Postgres>, Coverage), AuthError> {
    if access.starts_with("agent.access.") || access.starts_with("machine.access.") {
        return Err(Error::Unauthorized.into());
    }
    let (mut tx, state) = identity.store.begin(Lane::Snapshot).await?;
    let subject = identity
        .check_access(&mut tx, access, Audience::Owner, state.authority_epoch)
        .await?;
    let projects = service::owner_projects(&mut tx, subject.issuer_id(), project).await?;
    let coverage = Coverage::new(subject, projects, None)?;
    Ok((tx, coverage))
}
