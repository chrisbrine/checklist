//! Request-scoped MCP entry context, coverage snapshots, and pending-note observation.

use super::{
    AgentAction, AgentScope, ReadContext,
    live_actions::{
        LiveAgentActions, live_agent_actions, live_agent_actions_all,
        live_agent_actions_with_primary,
    },
};
use checklist_domain::identity::{Audience, Permission};
use checklist_store_admission::Scope;
use checklist_store_communication_service::communication::{
    PICKUP_ROLES, PendingSelection, current_designation, pending_notes,
};
use checklist_store_core::{AuthError, Error, Lane};
use checklist_store_identity::CredentialIdentity;
use checklist_store_projects::ReadError;
use serde_json::Value;
use sqlx::PgConnection;
use std::{
    any::Any,
    cell::RefCell,
    future::Future,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};
use uuid::Uuid;

#[derive(Clone, Eq, PartialEq)]
struct McpCoverage {
    issuer_id: String,
    principal: String,
    generation: i64,
    authority_epoch: i64,
    projects: Vec<LiveAgentActions>,
    designation: Option<(Uuid, String, i64)>,
}

#[derive(Clone)]
pub struct McpEntry {
    pub identity: CredentialIdentity,
    primary_project: Option<String>,
    coverage: McpCoverage,
    observation: bool,
}

impl McpEntry {
    pub fn into_coverage(self) -> impl Eq + Send + Sync + use<> {
        self.coverage
    }
}

impl McpEntry {
    fn project_actions(&self, project: &str) -> Option<&LiveAgentActions> {
        self.coverage
            .projects
            .iter()
            .find(|actions| actions.project == project)
    }

    pub fn catalog_permissions(&self, tools: &[Vec<AgentAction>]) -> (Option<String>, Vec<bool>) {
        let live = self
            .primary_project
            .as_deref()
            .and_then(|p| self.project_actions(p));
        catalog_permissions_from(live, tools)
    }

    fn select_project_action(
        &self,
        project: &str,
        actions: &[AgentAction],
    ) -> Option<(AgentAction, i64)> {
        let live = self.project_actions(project)?;
        let action = actions.iter().copied().find(|a| live.permits(*a))?;
        Some((action, live.generation))
    }

    pub fn admission_scope<'a>(&self, project: Option<&'a str>) -> Option<Scope<'a>> {
        match project {
            Some(id) => Some(Scope::Project {
                id,
                grant_generation: self.project_actions(id)?.generation,
            }),
            None => Some(Scope::Installation),
        }
    }

    pub fn command_scope(&self, project: &str) -> Option<AgentScope> {
        Some(AgentScope::Project(
            self.project_actions(project)?.generation,
        ))
    }
}

pub fn catalog_permissions_from(
    live: Option<&LiveAgentActions>,
    tools: &[Vec<AgentAction>],
) -> (Option<String>, Vec<bool>) {
    let permitted = tools
        .iter()
        .map(|actions| matches_any(live, actions))
        .collect();
    (live.map(|actions| actions.project.clone()), permitted)
}

fn matches_any(live: Option<&LiveAgentActions>, actions: &[AgentAction]) -> bool {
    live.is_some_and(|live| actions.iter().any(|action| live.permits(*action)))
}

struct McpRequestScope {
    primary_id: usize,
    access: String,
    entry: McpEntry,
}

thread_local! {
    static ACTIVE_SCOPE: RefCell<Option<Arc<McpRequestScope>>> = const { RefCell::new(None) };
}

struct ScopeGuard(Option<Arc<McpRequestScope>>);

impl Drop for ScopeGuard {
    fn drop(&mut self) {
        let previous = self.0.take();
        ACTIVE_SCOPE.with(|cell| {
            cell.replace(previous);
        });
    }
}

struct ScopedFuture<F> {
    scope: Option<Arc<McpRequestScope>>,
    future: Pin<Box<F>>,
}

impl<F: Future> Future for ScopedFuture<F> {
    type Output = F::Output;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let scope = self.scope.clone();
        let _guard = ScopeGuard(ACTIVE_SCOPE.with(|cell| cell.replace(scope)));
        self.future.as_mut().poll(cx)
    }
}

pub async fn load_mcp_entry(
    ctx: &ReadContext<'_>,
    access: &str,
    observation: bool,
) -> Result<McpEntry, AuthError> {
    let (mut tx, state) = if observation {
        ctx.primary.begin_observation().await?
    } else {
        ctx.primary.begin(Lane::Snapshot).await?
    };
    let identity = ctx
        .credentials
        .check_access(&mut tx, access, Audience::Agent, state.authority_epoch)
        .await?;
    let (primary_project, projects) =
        live_agent_actions_with_primary(&mut tx, &identity.id).await?;
    let designation = current_designation(&mut tx, &identity)
        .await
        .map_err(|error| match error {
            ReadError::Auth(error) => error,
            ReadError::Rule(..) => Error::Unauthorized.into(),
        })?
        .map(|value| (value.id, value.home_project, value.generation));
    tx.commit().await?;
    let coverage = McpCoverage {
        issuer_id: identity.id.clone(),
        principal: identity.principal.clone(),
        generation: identity.generation,
        authority_epoch: identity.epoch,
        projects,
        designation,
    };
    Ok(McpEntry {
        identity,
        primary_project,
        coverage,
        observation,
    })
}

pub async fn mcp_coverage_matches(
    ctx: &ReadContext<'_>,
    access: &str,
    handle: &(dyn Any + Send + Sync),
) -> bool {
    let Some(expected) = handle.downcast_ref::<McpEntry>() else {
        return false;
    };
    load_mcp_entry(ctx, access, expected.observation)
        .await
        .is_ok_and(|current| current.coverage == expected.coverage)
}

pub fn scope_mcp_handle<F: Future>(
    primary_id: usize,
    access: &str,
    handle: &Arc<dyn Any + Send + Sync>,
    future: F,
) -> impl Future<Output = F::Output> {
    let scope = handle.downcast_ref::<McpEntry>().map(|entry| {
        Arc::new(McpRequestScope {
            primary_id,
            access: access.to_owned(),
            entry: entry.clone(),
        })
    });
    ScopedFuture {
        scope,
        future: Box::pin(future),
    }
}

pub fn without_mcp_scope<F: Future>(future: F) -> impl Future<Output = F::Output> {
    ScopedFuture {
        scope: None,
        future: Box::pin(future),
    }
}

pub fn active_mcp_entry(primary_id: usize, access: &str) -> Option<McpEntry> {
    ACTIVE_SCOPE.with(|cell| {
        let borrowed = cell.borrow();
        let scope = borrowed.as_ref()?;
        (scope.primary_id == primary_id && scope.access == access).then(|| scope.entry.clone())
    })
}

pub async fn observe_pending_notes(
    db: &mut PgConnection,
    caller: &CredentialIdentity,
    project: Option<&str>,
) -> Result<Option<Value>, ReadError> {
    let pickup = PICKUP_ROLES.map(|role| AgentAction {
        method: "session_inbox",
        capability: "session_inbox",
        role,
        permission: Permission::Read,
    });
    let eligible: Vec<String> = live_agent_actions_all(db, &caller.id)
        .await?
        .into_iter()
        .filter(|live| pickup.iter().any(|action| live.permits(*action)))
        .map(|live| live.project)
        .collect();
    if eligible.is_empty() {
        return Ok(None);
    }
    let designated = current_designation(db, caller)
        .await?
        .is_some_and(|current| eligible.contains(&current.home_project));
    let selection = PendingSelection {
        explicit_project: project,
        eligible_projects: &eligible,
        designated,
    };
    pending_notes(db, caller, selection).await
}

pub async fn authorize_project_actions(
    ctx: &ReadContext<'_>,
    primary_id: usize,
    access: &str,
    project: &str,
    actions: &[AgentAction],
) -> Result<(CredentialIdentity, AgentAction, i64), AuthError> {
    if let Some(entry) = active_mcp_entry(primary_id, access)
        && let Some((action, generation)) = entry.select_project_action(project, actions)
    {
        return Ok((entry.identity, action, generation));
    }
    let (mut tx, state) = ctx.primary.begin(Lane::Snapshot).await?;
    let identity = ctx
        .credentials
        .check_access(&mut tx, access, Audience::Agent, state.authority_epoch)
        .await?;
    let live = live_agent_actions(&mut tx, &identity.id, Some(project))
        .await?
        .ok_or(Error::Unauthorized)?;
    let action = actions
        .iter()
        .copied()
        .find(|action| live.permits(*action))
        .ok_or(Error::Unauthorized)?;
    tx.commit().await?;
    Ok((identity, action, live.generation))
}
