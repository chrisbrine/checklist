//! Authenticated owner-only Needs You snapshot boundary.
use crate::{
    Error, Store,
    activity::{ActivityRequest, AuthorizeActivity},
    base::Lane,
    identity::{ActivityAuthority, AuthError, IdentityService},
    projects::ReadError,
};
use checklist_store_owner_service::owner_inbox as service;
use checklist_store_review_mutations::review::DirectionProof;
use serde_json::Value;
pub use service::{
    WorkspaceCursorKey, WorkspaceQuery, request_detail, request_detail_from_row, validate_form,
    validate_form_from_row, validate_review_answer,
};
use sqlx::PgConnection;
use std::sync::Arc;
pub async fn workspace(
    store: &Store,
    identity: Arc<IdentityService>,
    access: &str,
    input: &WorkspaceQuery,
    cursors: &WorkspaceCursorKey,
) -> Result<Value, AuthError> {
    if access.starts_with("agent.access.") || access.starts_with("machine.access.") {
        return Err(Error::Unauthorized.into());
    }
    service::validate_query(input)?;
    let authority = ActivityAuthority::new(identity, access)?;
    service::workspace(&Snapshot { store, authority }, input, cursors).await
}
struct Snapshot<'a> {
    store: &'a Store,
    authority: ActivityAuthority,
}
impl service::WorkspaceAuthority for Snapshot<'_> {
    async fn snapshot(&self) -> Result<service::WorkspaceSnapshot, AuthError> {
        let (mut db, _) = self.store.begin(Lane::Snapshot).await?;
        let coverage = self
            .authority
            .authorize(
                &mut db,
                ActivityRequest {
                    method: "workspace",
                    project: None,
                },
            )
            .await?;
        Ok(service::WorkspaceSnapshot {
            db,
            projects: coverage
                .project_ids()
                .into_iter()
                .map(str::to_owned)
                .collect(),
            binding: coverage.binding(self.store.identity()),
        })
    }
}
pub async fn review_context(
    store: &Store,
    db: &mut PgConnection,
    project: &str,
    review: &str,
    principal: &str,
) -> Result<Value, ReadError> {
    service::review_context(
        &DirectionProof {
            identity: store.identity,
            admission_key: &store.admission_key,
        },
        db,
        project,
        review,
        principal,
    )
    .await
}
