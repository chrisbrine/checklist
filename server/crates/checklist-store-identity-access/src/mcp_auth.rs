use crate::{IdentityService, Subject, owner::AgentScope};
use checklist_domain::identity::Audience;
use checklist_store_admission::Scope;
use checklist_store_core::AuthError;
use checklist_store_identity_service::assembly::mcp_auth::{self, McpEntry};
use std::{any::Any, future::Future, sync::Arc};

impl IdentityService {
    pub(crate) fn primary_id(&self) -> usize {
        Arc::as_ptr(&self.primary) as usize
    }

    pub async fn mcp_entry_handle(
        &self,
        access: &str,
        observation: bool,
    ) -> Result<(Subject, Arc<dyn Any + Send + Sync>), AuthError> {
        let entry = mcp_auth::load_mcp_entry(&self.read_context(), access, observation).await?;
        Ok((
            Subject::from_credential(entry.identity.clone())?,
            Arc::new(entry),
        ))
    }

    pub async fn mcp_response_coverage(
        &self,
        access: &str,
        observation: bool,
    ) -> Result<impl Eq + Send + Sync + use<>, AuthError> {
        Ok(
            mcp_auth::load_mcp_entry(&self.read_context(), access, observation)
                .await?
                .into_coverage(),
        )
    }

    pub async fn mcp_coverage_matches_handle(
        &self,
        access: &str,
        handle: &(dyn Any + Send + Sync),
    ) -> bool {
        mcp_auth::mcp_coverage_matches(&self.read_context(), access, handle).await
    }

    pub fn scope_mcp_handle<F: Future>(
        &self,
        access: &str,
        handle: &Arc<dyn Any + Send + Sync>,
        future: F,
    ) -> impl Future<Output = F::Output> {
        mcp_auth::scope_mcp_handle(self.primary_id(), access, handle, future)
    }

    pub fn without_mcp_scope<F: Future>(&self, future: F) -> impl Future<Output = F::Output> {
        mcp_auth::without_mcp_scope(future)
    }

    pub(crate) fn scoped_mcp_entry(&self, access: &str) -> Option<McpEntry> {
        mcp_auth::active_mcp_entry(self.primary_id(), access)
    }

    pub(crate) fn scoped_mcp_subject(&self, access: &str, audience: Audience) -> Option<Subject> {
        let entry = (audience == Audience::Agent).then(|| self.scoped_mcp_entry(access))??;
        Subject::from_credential(entry.identity).ok()
    }

    pub(crate) fn scoped_agent_scope<'a>(
        &self,
        access: &str,
        audience: Audience,
        project: Option<&'a str>,
    ) -> Option<(Subject, Scope<'a>)> {
        let entry = (audience == Audience::Agent).then(|| self.scoped_mcp_entry(access))??;
        let scope = entry.admission_scope(project)?;
        Some((Subject::from_credential(entry.identity).ok()?, scope))
    }

    pub(crate) fn scoped_agent_command_scope(
        &self,
        access: &str,
        project: &str,
    ) -> Option<(Subject, AgentScope)> {
        let entry = self.scoped_mcp_entry(access)?;
        let scope = entry.command_scope(project)?;
        Some((Subject::from_credential(entry.identity).ok()?, scope))
    }
}
