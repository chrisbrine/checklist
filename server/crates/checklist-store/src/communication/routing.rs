use super::*;
use checklist_domain::{communication::Audience, identity::Permission};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const PICKUP_ROLES: [&str; 3] = ["worker", "reviewer", "orchestrator"];

pub fn pickup_actions(method: &'static str) -> [crate::identity::AgentAction; 3] {
    PICKUP_ROLES.map(|role| crate::identity::AgentAction {
        method,
        capability: method,
        role,
        permission: if method == "session_inbox" { Permission::Read } else { Permission::Write },
    })
}

#[derive(sqlx::FromRow)]
pub(super) struct LiveSession {
    pub session_id: String,
    pub principal: String,
    pub generation: i64,
    pub label: String,
    pub grant_generation: i64,
    #[sqlx(skip)]
    pub designation: Option<DesignationFence>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct DesignationFence {
    pub id: Uuid,
    pub generation: i64,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct ReplyGrant {
    pub(super) project_grant_generation: i64,
    pub(super) designation: Option<DesignationFence>,
}

pub(super) async fn live_session(
    db: &mut PgConnection,
    project: &str,
    session: &str,
    capability: Option<&str>,
) -> Result<Option<LiveSession>, Fault> {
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
         WHERE s.id=$2 AND s.state IN ('active','connected') AND s.ended_at IS NULL
           AND i.generation=s.authorization_generation AND i.principal=s.principal
           AND sp.status='active' AND sp.generation=s.authorization_generation
           AND m.generation=b.machine_generation AND w.revision=b.workspace_revision
           AND mg.generation=b.machine_grant_generation
           AND i.revoked_at IS NULL AND m.revoked_at IS NULL AND g.revoked_at IS NULL
           AND w.revoked_at IS NULL AND mg.revoked_at IS NULL
           AND ($3::text IS DISTINCT FROM 'session_inbox'
                OR (s.state='active' AND (b.attestation->'roles') ?| $4))
           AND ($3::text IS NULL OR (g.capabilities ? $3 AND wc.capabilities ? $3
                 AND mg.capabilities ? $3 AND (b.attestation->'capabilities') ? $3))
         FOR SHARE OF s,i,sp,g,b,w,wc,m,mg",
    ).bind(project).bind(session).bind(capability).bind(&PICKUP_ROLES[..]).fetch_optional(db).await?)
}

#[derive(Clone, Debug)]
pub(super) struct Target {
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
pub(super) struct Route {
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

pub(super) async fn handlers(
    db: &mut PgConnection,
    project: &str,
    task: Option<&str>,
    triage: Option<&str>,
    audience: Audience,
    sender: Option<&str>,
) -> Result<Route, Fault> {
    let mut route = Route::default();
    let mut holder_label = None;
    if let Some(task) = task {
        let handlers = sqlx::query_as::<_, Handler>(
            "WITH RECURSIVE current AS (
               SELECT a.id,a.session_id,a.authorization_generation,
                      a.parent_attempt_id,ARRAY[a.id] AS visited
               FROM checklist.tickets t JOIN checklist.attempts a
                 ON a.project_id=t.project_id AND a.task_id=t.id AND a.id=t.active_attempt_id
               WHERE t.project_id=$1 AND t.id=$2 AND a.state='active'
               UNION ALL
               SELECT a.id,a.session_id,a.authorization_generation,a.parent_attempt_id, c.visited||a.id
               FROM current c JOIN checklist.attempts a
                 ON a.project_id=$1 AND a.task_id=$2 AND a.parent_attempt_id=c.id
               WHERE a.state='active' AND NOT a.id=ANY(c.visited) AND cardinality(c.visited)<32
             ) SELECT id::text,session_id::text,authorization_generation::bigint AS generation,
                      parent_attempt_id IS NOT NULL AS child
               FROM current WHERE session_id IS NOT NULL AND authorization_generation IS NOT NULL
               ORDER BY child,session_id,id",
        ).bind(project).bind(task).fetch_all(&mut *db).await?;
        for h in handlers {
            if let Some(session) =
                recipient(db, project, &h.session_id).await?
                && session.generation == h.generation
            {
                if holder_label.is_none() {
                    holder_label = Some(session.label.clone());
                }
                if audience != Audience::Orchestrator && sender != Some(h.session_id.as_str()) {
                    route.add(session.target(
                        if h.child {
                            "registered_child"
                        } else {
                            "handler"
                        },
                        Some(h.id),
                    ));
                }
            }
        }
    }
    let orchestrator = sqlx::query_as::<_, Orchestrator>(
        "SELECT o.id::text,o.triage_id::text,g.name,t.key AS task_key,o.session_id::text,
                o.authorization_generation::bigint AS generation,o.state
         FROM checklist.triage_orchestrations o JOIN checklist.triages g
           ON g.project_id=o.project_id AND g.id=o.triage_id
         LEFT JOIN checklist.tickets t ON t.project_id=o.project_id AND t.id=$2
         WHERE o.project_id=$1 AND o.ended_at IS NULL
           AND o.triage_id=COALESCE($3,(SELECT m.triage_id FROM checklist.triage_memberships m
                          WHERE m.project_id=$1 AND m.task_id=$2 AND m.exited_at IS NULL))",
    )
    .bind(project)
    .bind(task)
    .bind(triage)
    .fetch_optional(&mut *db)
    .await?;
    route.pickup = holder_label.is_none() && orchestrator.is_none();
    if audience == Audience::Orchestrator && orchestrator.is_none() && triage.is_none() {
        return Err(Fault::code("TRIAGE_ORCHESTRATOR_REQUIRED"));
    }
    if let Some(o) = orchestrator
        && audience != Audience::Holder
        && sender != Some(o.session_id.as_str())
    {
        let session = recipient(db, project, &o.session_id).await?;
        if let Some(session) =
            session.filter(|s| s.generation == o.generation && o.state == "active")
        {
            if !route.targets.contains_key(&o.session_id) {
                let copy_label = if let Some(key) = o.task_key {
                    let label = match (holder_label.as_deref(), route.targets.is_empty(), audience)
                    {
                        (Some(holder), false, _) => {
                            format!("Also sent to {holder}, which holds {key}.")
                        }
                        (Some(holder), true, Audience::Orchestrator) => {
                            format!("Sent to the Triage orchestrator only; {holder} holds {key}.")
                        }
                        (Some(holder), true, _) => format!("Sent by {holder}, which holds {key}."),
                        (None, _, _) => {
                            format!("{key} has no current holder; sent to the Triage orchestrator.")
                        }
                    };
                    let label_for_holders = format!(
                        "Also sent to {}, which orchestrates {}.",
                        session.label, o.name
                    );
                    for holder in route.targets.values_mut() {
                        holder.label = Some(label_for_holders.clone());
                    }
                    label
                } else {
                    format!("Triage note for {}.", o.name)
                };
                let mut copy = session.target("triage_orchestrator", None);
                copy.label = Some(copy_label);
                copy.triage = Some(o.triage_id);
                copy.orchestration = Some(o.id);
                route.add(copy);
            }
        } else if audience == Audience::Orchestrator {
            return Err(Fault::code("RECIPIENT_CHANGED"));
        } else if !route.targets.contains_key(&o.session_id) {
            route.stale = Some(json!({
                "state":"not_delivered_binding_stale","recipient_session_id":o.session_id,
                "recipient_role":"triage_orchestrator","project_id":project,
                "triage_id":o.triage_id,"orchestration_id":o.id,
                "binding_authorization_generation":o.generation.to_string(),
                "recipient_display":o.session_id,"reason":"The Triage orchestrator binding is stale."
            }));
        }
    }
    Ok(route)
}

pub(super) async fn recipient(
    db: &mut PgConnection,
    project: &str,
    session: &str,
) -> Result<Option<LiveSession>, Fault> {
    if let Some(direct) = live_session(db, project, session, Some("session_inbox")).await? {
        return Ok(Some(direct));
    }
    designated_recipient(db, session).await
}

pub(super) async fn designated_recipient(
    db: &mut PgConnection,
    session: &str,
) -> Result<Option<LiveSession>, Fault> {
    Ok(
        super::designation::current(db, session, None, Some("session_inbox"))
            .await?
            .map(|(_, live)| live),
    )
}

pub(crate) async fn check_delivery_recipient(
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
