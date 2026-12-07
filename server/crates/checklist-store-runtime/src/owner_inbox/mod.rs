//! Authenticated owner-only Needs You snapshot boundary.
use crate::{
    Error, Store,
    activity::Authority,
    identity::{ActivityAuthority, AuthError, IdentityService},
};
use checklist_store_owner_service::owner_inbox as service;
use serde_json::Value;
pub use service::{
    WorkspaceActivityQuery, WorkspaceAdmissionQuery, WorkspaceCursorKey, WorkspaceOverviewQuery,
    WorkspaceQuery, WorkspaceRead, WorkspaceRequestSearch, overview_surface, request_detail,
    request_detail_from_row, validate_form, validate_form_from_row, validate_review_answer,
};
use std::sync::Arc;
pub async fn workspace<'a>(
    store: &Store,
    identity: Arc<IdentityService>,
    access: &str,
    input: impl Into<WorkspaceRead<'a>>,
    cursors: &WorkspaceCursorKey,
) -> Result<Value, AuthError> {
    let authority = workspace_authority(identity, access)?;
    let input = input.into();
    if let WorkspaceRead::Requests(input) = input {
        service::validate_query(input)?;
    }
    let snapshot = service::WorkspaceSnapshot::read(&store.primary, &Authority(&authority)).await?;
    match input {
        WorkspaceRead::Requests(input) => service::workspace(snapshot, input, cursors).await,
        WorkspaceRead::RequestSearch(input) => {
            service::workspace_request_search(snapshot, input, cursors).await
        }
        WorkspaceRead::Activity(input) => {
            service::workspace_activity(snapshot, input, cursors).await
        }
        WorkspaceRead::Admission(input) => service::workspace_admission(snapshot, input).await,
        WorkspaceRead::Overview(input) => {
            service::workspace_overview(snapshot, input, cursors).await
        }
    }
}

fn workspace_authority(
    identity: Arc<IdentityService>,
    access: &str,
) -> Result<ActivityAuthority, AuthError> {
    if access.starts_with("agent.access.") || access.starts_with("machine.access.") {
        return Err(Error::Unauthorized.into());
    }
    ActivityAuthority::new(identity, access)
}
