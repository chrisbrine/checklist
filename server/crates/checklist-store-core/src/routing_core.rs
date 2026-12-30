//! Core live-session routing and designation fence primitives sunk for DAG balance (CL-1016).

pub mod designation;

use crate::{BROKER_PROJECT_BINDING, Error};
use serde::{Deserialize, Serialize};
use sqlx::PgConnection;
use std::collections::HashMap;
use std::sync::OnceLock;
use uuid::Uuid;

pub const PICKUP_ROLES: [&str; 3] = ["worker", "reviewer", "orchestrator"];

#[derive(Clone, sqlx::FromRow)]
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

/// The row locks that fence a routed write against a concurrent revocation.
pub const LIVE_SESSION_LOCK: &str =
    "FOR SHARE OF s,i,b,sp,g,bw,bwc,machine,im,pg_primary,mg_primary,mg";

pub async fn live_session(
    db: &mut PgConnection,
    project: &str,
    session: &str,
    capability: Option<&str>,
) -> Result<Option<LiveSession>, Error> {
    live_session_holding(db, project, session, capability, LIVE_SESSION_LOCK).await
}

pub async fn live_session_holding(
    db: &mut PgConnection,
    project: &str,
    session: &str,
    capability: Option<&str>,
    lock: &str,
) -> Result<Option<LiveSession>, Error> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(live_session_sql(lock)))
        .bind(project)
        .bind(session)
        .bind(capability)
        .bind(&PICKUP_ROLES[..])
        .fetch_optional(db)
        .await?)
}

static LOCKED_LIVE_SESSION_SQL: OnceLock<String> = OnceLock::new();
static READ_LIVE_SESSION_SQL: OnceLock<String> = OnceLock::new();
static LOCKED_LIVE_SESSIONS_MANY_SQL: OnceLock<String> = OnceLock::new();

pub async fn live_sessions(
    db: &mut PgConnection,
    project: &str,
    sessions: &[&str],
    capability: Option<&str>,
) -> Result<HashMap<String, LiveSession>, Error> {
    if sessions.is_empty() {
        return Ok(HashMap::new());
    }
    let rows: Vec<LiveSession> = sqlx::query_as(sqlx::AssertSqlSafe(live_sessions_many_sql()))
        .bind(project)
        .bind(sessions)
        .bind(capability)
        .bind(&PICKUP_ROLES[..])
        .fetch_all(db)
        .await?;
    Ok(rows
        .into_iter()
        .map(|s| (s.session_id.clone(), s))
        .collect())
}

fn live_sessions_many_sql() -> &'static str {
    LOCKED_LIVE_SESSIONS_MANY_SQL.get_or_init(|| {
        format!(
            include_str!("routing_core/live_sessions_many.sql"),
            binding = BROKER_PROJECT_BINDING,
            lock = LIVE_SESSION_LOCK
        )
    })
}

fn live_session_sql(lock: &str) -> &'static str {
    debug_assert!(lock.is_empty() || lock == LIVE_SESSION_LOCK);
    if lock.is_empty() {
        READ_LIVE_SESSION_SQL.get_or_init(|| {
            format!(
                include_str!("routing_core/live_session.sql"),
                binding = BROKER_PROJECT_BINDING,
                lock = ""
            )
        })
    } else {
        LOCKED_LIVE_SESSION_SQL.get_or_init(|| {
            format!(
                include_str!("routing_core/live_session.sql"),
                binding = BROKER_PROJECT_BINDING,
                lock = LIVE_SESSION_LOCK
            )
        })
    }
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

pub async fn designated_recipient(
    db: &mut PgConnection,
    session: &str,
) -> Result<Option<LiveSession>, Error> {
    Ok(
        designation::current(db, session, None, Some("session_inbox"))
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
        designated_recipient(db, session).await?
    } else {
        live_session(db, project, session, Some("session_inbox")).await?
    };
    Ok(live.is_some_and(|live| live.generation == generation && live.grant() == grant))
}

#[cfg(test)]
mod live_session_sql_tests {
    use super::*;

    #[test]
    fn live_session_sql_is_built_once_per_lock_with_every_fragment_expanded() {
        for lock in ["", LIVE_SESSION_LOCK] {
            let sql = live_session_sql(lock);
            assert!(std::ptr::eq(sql, live_session_sql(lock)));
            assert!(!sql.contains("{binding}") && !sql.contains("{lock}"));
            assert!(sql.contains(BROKER_PROJECT_BINDING));
        }
        assert!(live_session_sql(LIVE_SESSION_LOCK).contains(LIVE_SESSION_LOCK));
        assert!(!live_session_sql("").contains("FOR SHARE OF s,i,b"));
        let many = live_sessions_many_sql();
        assert!(std::ptr::eq(many, live_sessions_many_sql()));
        assert!(!many.contains("{binding}") && !many.contains("{lock}"));
        assert!(many.contains(BROKER_PROJECT_BINDING) && many.contains(LIVE_SESSION_LOCK));
    }
}
