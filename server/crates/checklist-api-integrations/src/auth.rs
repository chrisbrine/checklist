//! Authorization, browser refusal, orchestrator designation (`CL-532`), and rule-change gates (§7.2–§7.5).
use std::collections::BTreeSet;

use checklist_domain::identity::{Audience as A, Permission};
use checklist_integration_core::IntegrationRefusalCode as R;
use checklist_store_core::{Error as StoreError, Lane};
use checklist_store_identity::CredentialIdentity;
use checklist_store_identity_service::assembly::authorization::grants;
use checklist_store_integrations::{ConnectionRecord, links};
use checklist_store_projects::project as load_project;
use checklist_store_routing::designation;
use checklist_store_runtime::identity::{AgentAction, IdentityService, Subject};
use serde_json::json;
use sqlx::PgConnection;

use crate::IntegrationApiService as Svc;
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
    pub(crate) fn is_privileged(&self) -> bool {
        self.is_owner() || self.is_orchestrator
    }
}
#[derive(Clone)]
pub struct SetupAuthority {
    pub caller: AuthenticatedCaller,
    pub(crate) methods: Option<Vec<&'static str>>,
}
pub(crate) fn setup_authority_required(msg: &str) -> ApiError {
    ApiError::refusal(R::IntegrationOwnerOrOrchestratorRequired, msg, json!({}))
}
pub fn reject_browser_token(access: &str) -> ApiRes<()> {
    if access.starts_with("browser.") && !checklist_store_core::is_browser_owner_token(access) {
        return Err(ApiError::browser_forbidden());
    }
    Ok(())
}
pub fn parse_client_audience(access: &str) -> ApiRes<A> {
    reject_browser_token(access)?;
    if checklist_store_core::is_owner_token(access) {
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
pub(crate) async fn filter_rule_allowed_projects(
    db: &mut PgConnection,
    pids: &[String],
) -> Vec<String> {
    let mut out = Vec::new();
    for pid in pids {
        if let Ok(proj) = load_project(db, pid).await
            && proj["archived"] != true
            && proj["policy"]["agent_rule_changes"] == "allowed"
        {
            out.push(pid.clone());
        }
    }
    out
}
pub(crate) async fn agent_rule_allowed_projects(
    db: &mut PgConnection,
    s: &Subject,
    methods: &[&'static str],
    perm: Permission,
) -> Result<Vec<String>, StoreError> {
    let (cred, mut seen) = (credential_identity(s), BTreeSet::new());
    for &m in methods {
        let rows = grants(db, &cred, None, Some(worker_action(m, perm))).await?;
        seen.extend(rows.into_iter().map(|(p, _)| p));
    }
    let pids: Vec<String> = seen.into_iter().collect();
    Ok(filter_rule_allowed_projects(db, &pids).await)
}
pub async fn require_integration_setup_authority(
    id: &IdentityService,
    access: &str,
    methods: &[&'static str],
) -> ApiRes<SetupAuthority> {
    let (mut tx, subject) = id
        .scoped_snapshot(access, parse_client_audience(access)?)
        .await?;
    let caller = AuthenticatedCaller {
        is_orchestrator: is_orch(&mut tx, &subject).await?,
        subject,
    };
    if caller.is_privileged() {
        tx.commit().await.map_err(StoreError::from)?;
        return Ok(SetupAuthority {
            caller,
            methods: None,
        });
    }
    let allowed =
        agent_rule_allowed_projects(&mut tx, &caller.subject, methods, Permission::Write).await?;
    tx.commit().await.map_err(StoreError::from)?;
    if allowed.is_empty() {
        return Err(setup_authority_required("setup authority required"));
    }
    Ok(SetupAuthority {
        caller,
        methods: Some(methods.to_vec()),
    })
}
pub(crate) async fn check_connection_manage_access(
    db: &mut PgConnection,
    auth: &SetupAuthority,
    conn: &ConnectionRecord,
) -> ApiRes<()> {
    let Some(methods) = auth.methods.as_deref() else {
        return Ok(());
    };
    let allowed =
        agent_rule_allowed_projects(db, &auth.caller.subject, methods, Permission::Write).await?;
    if allowed.is_empty() {
        return Err(setup_authority_required("setup authority required"));
    }
    let ls: Vec<_> = links::list_all_non_removed_links(db)
        .await?
        .into_iter()
        .filter(|l| l.connection_id == conn.id)
        .collect();
    let foreign = ls
        .iter()
        .any(|l| !allowed.iter().any(|p| p == &l.project_id));
    if foreign || (ls.is_empty() && conn.created_by != auth.caller.subject.principal()) {
        return Err(setup_authority_required("connection outside allowed scope"));
    }
    Ok(())
}
pub(crate) async fn precheck_connection_manage(
    svc: &Svc,
    auth: &SetupAuthority,
    conn: &ConnectionRecord,
) -> ApiRes<()> {
    if auth.methods.is_none() {
        return Ok(());
    }
    let (mut tx, _) = svc.store.primary().begin(Lane::Read).await?;
    check_connection_manage_access(&mut tx, auth, conn).await?;
    tx.commit().await.map_err(StoreError::from)?;
    Ok(())
}
pub(crate) async fn precheck_project_link_access(
    id: &IdentityService,
    access: &str,
    pid: &str,
    method: &'static str,
) -> ApiRes<()> {
    let aud = parse_client_audience(access)?;
    let (mut tx, subject) = id.scoped_snapshot(access, aud).await?;
    if aud == A::Agent {
        let act = Some(worker_action(method, Permission::Write));
        if grants(&mut tx, &credential_identity(&subject), Some(pid), act)
            .await?
            .is_empty()
        {
            return Err(ApiError::forbidden("project grant required"));
        }
    }
    let _ = require_project_rule_changes(&mut tx, pid, aud == A::Owner).await?;
    tx.commit().await.map_err(StoreError::from)?;
    Ok(())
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
pub use crate::commands::helpers::OrchestratorCommandPolicy;
