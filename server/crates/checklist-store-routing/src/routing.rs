use checklist_domain::communication::Audience;
use checklist_store_core::Error;
pub use checklist_store_core::routing_core::{
    DesignationFence, LiveSession, PICKUP_ROLES, ReplyGrant, Target, check_delivery_recipient,
};
use checklist_store_projects::Fault;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::{BTreeMap, HashMap};

pub async fn live_session(
    db: &mut PgConnection,
    project: &str,
    session: &str,
    capability: Option<&str>,
) -> Result<Option<LiveSession>, Fault> {
    checklist_store_core::routing_core::live_session(db, project, session, capability)
        .await
        .map_err(Fault::Store)
}

pub async fn live_sessions(
    db: &mut PgConnection,
    project: &str,
    sessions: &[&str],
    capability: Option<&str>,
) -> Result<HashMap<String, LiveSession>, Fault> {
    checklist_store_core::routing_core::live_sessions(db, project, sessions, capability)
        .await
        .map_err(Fault::Store)
}

#[derive(Default)]
pub struct Route {
    pub message_id: Option<String>,
    pub targets: BTreeMap<String, Target>,
    pub stale: Option<Value>,
    pub pickup: bool,
    /// Kept even when a handler delivery already covers this session.
    pub orchestrator_session: Option<String>,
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

mod capabilities;
mod handlers;
mod reply_roles;
pub use reply_roles::ReplyRoles;
mod preview_format;
pub use capabilities::{RecipientCapability, session_capabilities};
pub use handlers::{handlers, task_holders_many, transfer_orchestrator};
pub use preview_format::{PreviewTrace, project_preview_recipients, role_reason};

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

pub async fn recipient_generation(
    db: &mut PgConnection,
    project: &str,
    session: &str,
) -> Result<Option<i64>, Error> {
    let active: bool =
        sqlx::query_scalar("SELECT NOT archived FROM checklist.projects WHERE id=$1")
            .bind(project)
            .fetch_one(&mut *db)
            .await?;
    if !active {
        return Ok(None);
    }
    recipient(db, project, session)
        .await
        .map(|recipient| recipient.map(|recipient| recipient.generation))
        .map_err(|error| match error {
            Fault::Store(error) => error,
            Fault::Rule(..) => Error::Conflict,
        })
}

pub async fn recipients_many(
    db: &mut PgConnection,
    project: &str,
    sessions: &[&str],
) -> Result<HashMap<String, LiveSession>, Fault> {
    if sessions.is_empty() {
        return Ok(HashMap::new());
    }
    let mut resolved = live_sessions(db, project, sessions, Some("session_inbox")).await?;
    let missing: Vec<&str> = sessions
        .iter()
        .copied()
        .filter(|s| !resolved.contains_key(*s))
        .collect();
    if missing.is_empty() {
        return Ok(resolved);
    }
    let designated: Option<String> = sqlx::query_scalar(
        "SELECT d.session_id::text
         FROM checklist.orchestrator_head h
         JOIN checklist.orchestrator_designations d
           ON d.id = h.current_designation_id AND d.current
         WHERE d.session_id = ANY($1::text[])",
    )
    .bind(&missing)
    .fetch_optional(&mut *db)
    .await?;
    if let Some(session_id) = designated
        && let Some(live) = designated_recipient(db, &session_id).await?
    {
        resolved.insert(session_id, live);
    }
    Ok(resolved)
}

pub async fn designated_recipient(
    db: &mut PgConnection,
    session: &str,
) -> Result<Option<LiveSession>, Fault> {
    checklist_store_core::routing_core::designated_recipient(db, session)
        .await
        .map_err(Fault::Store)
}
