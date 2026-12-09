use checklist_domain::communication::Audience;
use checklist_store_core::Error;
use checklist_store_projects::Fault;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeMap;
use uuid::Uuid;

pub const PICKUP_ROLES: [&str; 3] = ["worker", "reviewer", "orchestrator"];

#[derive(sqlx::FromRow)]
pub struct LiveSession {
    pub session_id: String,
    pub principal: String,
    pub generation: i64,
    pub label: String,
    pub grant_generation: i64,
    #[sqlx(skip)]
    pub designation: Option<DesignationFence>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct DesignationFence {
    pub id: Uuid,
    pub generation: i64,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ReplyGrant {
    pub project_grant_generation: i64,
    pub designation: Option<DesignationFence>,
}

pub async fn live_session(
    db: &mut PgConnection,
    project: &str,
    session: &str,
    capability: Option<&str>,
) -> Result<Option<LiveSession>, Fault> {
    // Capability is either inbox pickup or the admitted designated worker action.
    Ok(sqlx::query_as(
        "SELECT s.id::text AS session_id,s.principal::text,s.authorization_generation::bigint AS generation,
            g.generation::bigint AS grant_generation,
            initcap(s.provider) || ' · ' || left(s.id::text,8) AS label
         FROM checklist.sessions s
         JOIN checklist.issuer_bindings i ON i.id=s.id AND i.kind='agent_session'
         JOIN checklist.session_projects sp ON sp.session_id=s.id AND sp.project_id=$1
         JOIN checklist.project_grants g ON g.issuer_id=s.id AND g.project_id=sp.project_id
         JOIN checklist.identity_broker_sessions b ON b.session_id=s.id
         JOIN checklist.workspace_grants w ON w.id=sp.workspace_id AND w.id=g.workspace_id
           AND w.id=b.workspace_id AND w.project_id=sp.project_id
         JOIN checklist.identity_workspace_capabilities wc ON wc.workspace_id=w.id
         JOIN checklist.issuer_bindings m ON m.id=s.machine_id AND m.id=w.machine_id
         JOIN checklist.project_grants mg ON mg.project_id=w.project_id AND mg.issuer_id=m.id
         CROSS JOIN LATERAL (SELECT b.attestation->'roles' ? 'worker' AS worker) roles
         WHERE s.id=$2 AND s.state IN ('active','connected') AND s.ended_at IS NULL
           AND i.generation=s.authorization_generation AND i.principal=s.principal
           AND sp.status='active' AND sp.generation=s.authorization_generation
           AND m.generation=b.machine_generation AND w.revision=b.workspace_revision
           AND mg.generation=b.machine_grant_generation
           AND i.revoked_at IS NULL AND m.revoked_at IS NULL AND g.revoked_at IS NULL
           AND w.revoked_at IS NULL AND mg.revoked_at IS NULL
           AND ($3::text IS DISTINCT FROM 'session_inbox'
                OR (s.state='active' AND (b.attestation->'roles') ?| $4))
           AND ($3::text IS NULL OR (
               checklist.capability_allows(g.capabilities, $3, roles.worker)
               AND checklist.capability_allows(wc.capabilities, $3, roles.worker)
               AND checklist.broker_capability_allows(b.attestation->'capabilities',
                   b.owner_capabilities, $3, roles.worker)
               AND checklist.capability_allows(mg.capabilities, $3, true)))
         FOR SHARE OF s,i,sp,g,b,w,wc,m,mg",
    ).bind(project).bind(session).bind(capability).bind(&PICKUP_ROLES[..]).fetch_optional(db).await?)
}

#[derive(Clone, Debug)]
pub struct Target {
    pub session: String,
    pub display: String,
    pub generation: i64,
    pub role: &'static str,
    pub attempt: Option<String>,
    pub grant: ReplyGrant,
    pub label: Option<String>,
    pub triage: Option<String>,
    pub orchestration: Option<String>,
}

impl LiveSession {
    pub fn grant(&self) -> ReplyGrant {
        ReplyGrant {
            project_grant_generation: self.grant_generation,
            designation: self.designation,
        }
    }

    pub fn target(self, role: &'static str, attempt: Option<String>) -> Target {
        let grant = self.grant();
        Target {
            session: self.session_id,
            display: self.label,
            generation: self.generation,
            role,
            attempt,
            grant,
            label: None,
            triage: None,
            orchestration: None,
        }
    }
}

#[derive(Default)]
pub struct Route {
    pub message_id: Option<String>,
    pub targets: BTreeMap<String, Target>,
    pub stale: Option<Value>,
    pub pickup: bool,
}

impl Route {
    pub fn add(&mut self, target: Target) {
        self.targets.entry(target.session.clone()).or_insert(target);
    }
}

#[derive(sqlx::FromRow)]
struct Handler {
    id: String,
    session_id: String,
    generation: i64,
    child: bool,
}

#[derive(sqlx::FromRow)]
struct Orchestrator {
    id: String,
    triage_id: String,
    name: String,
    task_key: Option<String>,
    session_id: String,
    generation: i64,
    state: String,
}

mod handlers;
pub use handlers::{handlers, transfer_orchestrator};

pub async fn recipient(
    db: &mut PgConnection,
    project: &str,
    session: &str,
) -> Result<Option<LiveSession>, Fault> {
    if let Some(direct) = live_session(db, project, session, Some("session_inbox")).await? {
        return Ok(Some(direct));
    }
    designated_recipient(db, session).await
}

pub async fn designated_recipient(
    db: &mut PgConnection,
    session: &str,
) -> Result<Option<LiveSession>, Fault> {
    Ok(
        super::designation::current(db, session, None, Some("session_inbox"))
            .await?
            .map(|(_, live)| live),
    )
}

pub async fn check_delivery_recipient(
    db: &mut PgConnection,
    project: &str,
    session: &str,
    generation: i64,
    grant: ReplyGrant,
) -> Result<bool, Error> {
    let live = if grant.designation.is_some() {
        designated_recipient(db, session).await
    } else {
        live_session(db, project, session, Some("session_inbox")).await
    };
    let live = match live {
        Ok(live) => live,
        Err(Fault::Store(error)) => return Err(error),
        Err(Fault::Rule(..)) => return Ok(false),
    };
    Ok(live.is_some_and(|live| live.generation == generation && live.grant() == grant))
}
