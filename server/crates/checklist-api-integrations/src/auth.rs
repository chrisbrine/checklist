//! Authorization, browser refusal, orchestrator designation (`CL-532`), and `agent_rule_changes` (§7.2–§7.5).

use std::sync::Arc;

use checklist_domain::identity::{Audience as A, Permission};
use checklist_integration_core::IntegrationRefusalCode as R;
use checklist_store_admission::{Access, Authorize, Caller, Scope};
use checklist_store_core::Error as StoreError;
use checklist_store_identity::CredentialIdentity;
use checklist_store_identity_service::assembly::authorization::grants;
use checklist_store_projects::project as load_project;
use checklist_store_routing::designation;
use checklist_store_runtime::identity::{AgentAction, IdentityService, Subject};
use serde_json::json;
use sqlx::PgConnection;

use crate::error::{ApiError, ApiRes};

#[derive(Clone)]
pub struct AuthenticatedCaller {
    pub subject: Subject,
    pub is_orchestrator: bool,
}
impl AuthenticatedCaller {
    pub fn is_owner(&self) -> bool {
        self.subject.audience() == A::Owner
    }
}

pub fn reject_browser_token(access: &str) -> ApiRes<()> {
    if access.starts_with("browser.") {
        return Err(ApiError::browser_forbidden());
    }
    Ok(())
}

pub fn parse_client_audience(access: &str) -> ApiRes<A> {
    reject_browser_token(access)?;
    if access.starts_with("owner.access.") {
        Ok(A::Owner)
    } else if access.starts_with("agent.access.") {
        Ok(A::Agent)
    } else {
        Err(ApiError::from(
            checklist_store_core::AuthError::Unauthenticated,
        ))
    }
}

pub(crate) fn require_owner_audience(access: &str) -> ApiRes<()> {
    match parse_client_audience(access)? {
        A::Owner => Ok(()),
        A::Agent => Err(ApiError::refusal(
            R::HumanChannelRequired,
            "owner required",
            json!({}),
        )),
        A::Machine | A::Browser => Err(ApiError::browser_forbidden()),
    }
}

pub fn credential_identity(s: &Subject) -> CredentialIdentity {
    CredentialIdentity {
        audience: s.audience(),
        id: s.issuer_id().to_owned(),
        principal: s.principal().to_owned(),
        generation: s.generation(),
        epoch: s.authority_epoch(),
    }
}

async fn is_orch(tx: &mut PgConnection, s: &Subject) -> ApiRes<bool> {
    if s.audience() != A::Agent {
        return Ok(false);
    }
    Ok(
        designation::current_read(tx, s.issuer_id(), s.generation(), None)
            .await?
            .is_some(),
    )
}

pub async fn authenticate_caller(
    id: &IdentityService,
    access: &str,
) -> ApiRes<AuthenticatedCaller> {
    let (mut tx, subject) = id
        .scoped_snapshot(access, parse_client_audience(access)?)
        .await?;
    let is_orchestrator = is_orch(&mut tx, &subject).await?;
    tx.commit().await.map_err(StoreError::from)?;
    Ok(AuthenticatedCaller {
        subject,
        is_orchestrator,
    })
}

pub async fn require_owner_or_orchestrator(
    id: &IdentityService,
    access: &str,
) -> ApiRes<AuthenticatedCaller> {
    let c = authenticate_caller(id, access).await?;
    if c.is_owner() || c.is_orchestrator {
        return Ok(c);
    }
    Err(ApiError::refusal(
        R::IntegrationOwnerOrOrchestratorRequired,
        "owner or orchestrator required",
        json!({}),
    ))
}

pub async fn authorized_read_projects(
    id: &IdentityService,
    access: &str,
    proj: Option<&str>,
    m: &'static str,
) -> ApiRes<(AuthenticatedCaller, Vec<String>)> {
    let aud = parse_client_audience(access)?;
    let (mut tx, subject) = id.scoped_snapshot(access, aud).await?;
    let is_orchestrator = is_orch(&mut tx, &subject).await?;
    let act = (aud == A::Agent).then_some(worker_action(m, Permission::Read));
    let rows = grants(&mut tx, &credential_identity(&subject), proj, act).await?;
    tx.commit().await.map_err(StoreError::from)?;
    let pids = rows.into_iter().map(|(p, _)| p).collect();
    Ok((
        AuthenticatedCaller {
            subject,
            is_orchestrator,
        },
        pids,
    ))
}

pub async fn require_project_rule_changes(
    db: &mut PgConnection,
    pid: &str,
    is_owner: bool,
) -> ApiRes {
    let proj = load_project(db, pid).await?;
    let d = json!({ "project_id": pid });
    if proj["archived"] == true {
        return Err(ApiError::new(
            axum::http::StatusCode::CONFLICT,
            "PROJECT_ARCHIVED",
            "archived",
            d,
        ));
    }
    if !is_owner && proj["policy"]["agent_rule_changes"] != "allowed" {
        return Err(ApiError::refusal(
            R::HumanChannelRequired,
            "agent_rule_changes=owner_only",
            d,
        ));
    }
    Ok(proj)
}

pub const fn worker_action(method: &'static str, permission: Permission) -> AgentAction {
    AgentAction {
        method,
        capability: method,
        role: "worker",
        permission,
    }
}

pub struct OrchestratorCommandPolicy {
    pub identity: Arc<IdentityService>,
    pub access: String,
    pub method: &'static str,
}

impl Authorize for OrchestratorCommandPolicy {
    async fn authorize(
        &self,
        db: &mut PgConnection,
        caller: Caller<'_>,
        scope: Scope<'_>,
        access: Access<'_>,
    ) -> Result<(), StoreError> {
        let Caller::Issuer {
            id,
            principal,
            generation,
            authority_epoch,
            ..
        } = caller
        else {
            return Err(StoreError::Unauthorized);
        };
        if scope != Scope::Installation {
            return Err(StoreError::Unauthorized);
        }
        let s = self
            .identity
            .check_access(db, &self.access, A::Agent, authority_epoch)
            .await
            .map_err(|_| StoreError::Unauthorized)?;
        if s.issuer_id() != id || s.principal() != principal || s.generation() != generation {
            return Err(StoreError::Unauthorized);
        }
        match access {
            Access::Command { method } | Access::Receipt { method } if method == self.method => {}
            _ => return Err(StoreError::Unauthorized),
        }
        designation::current(db, id, Some(generation), None)
            .await
            .map_err(|_| StoreError::Unauthorized)?
            .ok_or(StoreError::Unauthorized)?;
        Ok(())
    }
}
