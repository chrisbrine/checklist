//! Review attempt/session binding reads and claim preconditions shared with `checklist-store-review` (CL-839).

use crate::review_auth::verify_binding_for;
use checklist_store_core::BROKER_PROJECT_BINDING;
use checklist_store_projects::{Actor, Fault};
use serde_json::Value;
use sqlx::PgConnection;

type Result<T> = std::result::Result<T, Fault>;

#[derive(sqlx::FromRow)]
pub struct Attempt {
    pub id: String,
    pub task: String,
    pub principal: Option<String>,
    pub session: Option<String>,
    pub generation: Option<i64>,
    pub revision: i64,
    pub epoch: i64,
    pub manifest: Option<String>,
    pub request: Option<String>,
    pub gate: Option<String>,
    pub phase: String,
    pub state: String,
    pub policy_revision: Option<i64>,
    pub return_triage: Option<String>,
    pub details: Value,
    pub verifier: Option<Vec<u8>>,
    parent: Option<String>,
    same_store: bool,
}

#[derive(sqlx::FromRow)]
pub struct Binding {
    pub principal: String,
    pub generation: i64,
    pub provider: String,
    pub installation: String,
    pub domain: String,
    pub workspace: String,
    pub workspace_revision: i64,
    pub roles: Value,
}

pub struct Claim<'a> {
    pub task: &'a str,
    pub ticket: &'a Value,
    pub current_attempt: Option<&'a str>,
    pub actor: &'a Actor,
}

/// True when an attempt's recorded execution binding JSON matches the live binding values.
pub fn binding_details_match(
    details: &Value,
    (installation, domain, workspace, workspace_revision): (&str, &str, &str, i64),
) -> bool {
    [
        ("installation", installation),
        ("execution_domain", domain),
        ("workspace_id", workspace),
    ]
    .into_iter()
    .all(|(k, v)| details[k] == v)
        && details["workspace_revision"] == workspace_revision
}

impl Attempt {
    pub fn same_store(&self) -> bool {
        self.same_store
    }

    pub fn bound_to(&self, binding: &Binding) -> bool {
        self.principal.as_deref() == Some(&binding.principal)
            && self.generation == Some(binding.generation)
            && binding_details_match(
                &self.details,
                (
                    &binding.installation,
                    &binding.domain,
                    &binding.workspace,
                    binding.workspace_revision,
                ),
            )
    }

    pub fn owned_by(&self, actor: &Actor, live: Option<&Binding>) -> bool {
        match live {
            Some(b) => self.session.as_deref() == Some(&actor.issuer) && self.bound_to(b),
            None => self.session.is_none() && self.principal.as_deref() == Some(&actor.principal),
        }
    }

    pub fn live_top(&self, claim: &Claim<'_>, phase: &str) -> Result<()> {
        if self.task != claim.task
            || self.parent.is_some()
            || self.state != "active"
            || self.phase != phase
            || !self.same_store
            || claim.current_attempt != Some(&self.id)
        {
            return Err(Fault::code("STALE_CLAIM"));
        }
        if self.details["policy_authority_revoked"] == true {
            return Err(Fault::code("POLICY_DENIED"));
        }
        Ok(())
    }
}

pub async fn binding(db: &mut PgConnection, p: &str, session: &str) -> Result<Option<Binding>> {
    lookup(db, p, session, true).await
}

pub async fn lookup(
    db: &mut PgConnection,
    p: &str,
    session: &str,
    lock: bool,
) -> Result<Option<Binding>> {
    let mut query = format!(
        include_str!("claim_binding.sql"),
        binding = BROKER_PROJECT_BINDING
    );
    if lock {
        query.push_str(" FOR SHARE OF s,i,b,sp,g,bw,bwc,machine,im,pg_primary,mg_primary,mg");
    }
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(query))
        .bind(p)
        .bind(session)
        .fetch_optional(db)
        .await?)
}

pub async fn authorized(db: &mut PgConnection, p: &str, actor: &Actor) -> Result<Option<Binding>> {
    if actor.proof.is_some() {
        return Ok(None);
    }
    let live = binding(db, p, &actor.issuer)
        .await?
        .ok_or_else(|| Fault::code("UNVERIFIED_SESSION"))?;
    if live.generation != actor.generation || live.principal != actor.principal {
        return Err(Fault::code("STALE_CLAIM"));
    }
    Ok(Some(live))
}

pub async fn validate_actor(
    db: &mut PgConnection,
    scope: (&str, &str),
    ticket: &Value,
    actor: &Actor,
    write: bool,
) -> Result<()> {
    if actor.proof.is_none() {
        verify_binding_for(db, scope, ticket, actor, write).await?;
    }
    Ok(())
}

pub fn allowed(policy: &Value, binding: &Binding, review: bool) -> bool {
    let (role, enrolled) = if review {
        ("reviewer", "reviewer")
    } else {
        ("implementer", "worker")
    };
    fn has(list: &Value, value: &str) -> bool {
        list.as_array()
            .is_some_and(|list| list.iter().any(|entry| entry == value))
    }
    has(&binding.roles, enrolled)
        && has(&policy["allowed_providers"], &binding.provider)
        && has(&policy["roles"][role]["providers"], &binding.provider)
}

pub async fn load(db: &mut PgConnection, p: &str, attempt: &str) -> Result<Attempt> {
    sqlx::query_as(
        "SELECT a.id::text,a.task_id::text AS task,a.principal::text,a.session_id::text AS session,
          a.revision::bigint,a.authorization_generation::bigint AS generation,a.token_epoch AS epoch,
          a.manifest_id::text AS manifest,a.review_request_id::text AS request,a.gate,a.phase,a.state,
          a.policy_revision::bigint,a.return_triage_id::text AS return_triage,a.details,
          a.token_verifier::bytea AS verifier,a.parent_attempt_id::text AS parent,
          COALESCE(a.authority_incarnation=i.incarnation AND a.authority_epoch=i.authority_epoch,false) AS same_store
         FROM checklist.attempts a CROSS JOIN checklist.installation i
         WHERE a.project_id=$1 AND a.id=$2 AND i.singleton",
    )
    .bind(p)
    .bind(attempt)
    .fetch_optional(db)
    .await?
    .ok_or_else(|| Fault::code("NOT_FOUND"))
}
