use super::{ReceivedQuery, Snapshot};
use crate::{
    identity::{AuthError, IdentityService},
    projects::{ReadError, ResourceView},
};
use checklist_store_agent_service::agents as service;
use std::sync::Arc;
pub async fn received(
    identity: Arc<IdentityService>,
    access: &str,
    session: &str,
    query: &ReceivedQuery,
    cursor_key: &[u8; 32],
) -> Result<ResourceView, AuthError> {
    service::received(&Snapshot { identity, access }, session, query, cursor_key).await
}
pub async fn received_body<P: Send>(
    identity: Arc<IdentityService>,
    access: &str,
    session: &str,
    query: &ReceivedQuery,
    reserve: impl FnOnce(usize) -> Option<P> + Send,
) -> Result<(String, P), ReadError> {
    service::received_body(&Snapshot { identity, access }, session, query, reserve).await
}
