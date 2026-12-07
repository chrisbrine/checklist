//! Signed owner control of one exact, previously enrolled native session.
mod transition;

use super::{
    Actor, EventDraft, Fault, FenceSet, Result, StoreGeneration, Subject, id, namespaces,
    retry_discovery, triages,
};
use crate::{admission::TransactionWork, projects::ReadError};
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeSet;

pub const CONNECTION_ACCESS: &[&str] = &["connection_allow", "connection_revoke"];

pub struct PreparedConnection {
    project: String,
    target: Address,
    fences: FenceSet,
}

struct Address {
    task: String,
    session: String,
    installation: String,
    generation: i64,
    revision: i64,
}

impl Address {
    fn parse(args: &Value) -> Result<Self> {
        let fields = args
            .as_object()
            .filter(|fields| fields.len() == 5)
            .ok_or(Error::InvalidInput)?;
        let field = |name| id(fields.get(name).unwrap_or(&Value::Null)).map(str::to_owned);
        let generation = args["authorization_generation"]
            .as_str()
            .and_then(|value| value.parse::<i64>().ok().filter(|n| n.to_string() == value))
            .filter(|n| *n > 0)
            .ok_or(Error::InvalidInput)?;
        let revision = args["expected_revision"]
            .as_i64()
            .filter(|n| *n > 0)
            .ok_or(Error::InvalidInput)?;
        Ok(Self {
            task: field("task_id")?,
            session: field("session_id")?,
            installation: field("installation")?,
            generation,
            revision,
        })
    }

    async fn namespaces(&self, db: &mut PgConnection, project: &str) -> Result<BTreeSet<String>> {
        let tasks: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT task_id::text FROM checklist.attempts
             WHERE project_id=$1 AND session_id=$2 AND authorization_generation=$3
               AND state='active'",
        )
        .bind(project)
        .bind(&self.session)
        .bind(self.generation)
        .fetch_all(&mut *db)
        .await?;
        let mut storage = BTreeSet::new();
        for task in tasks {
            storage.extend(namespaces(db, project, &task).await?);
        }
        Ok(storage)
    }
}

pub async fn prepare_connection(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
) -> std::result::Result<PreparedConnection, ReadError> {
    let target = Address::parse(args)?;
    let fences = FenceSet {
        projects: BTreeSet::from([project.to_owned()]),
        storage: target.namespaces(db, project).await?,
    };
    fences.lock(db).await?;
    Ok(PreparedConnection {
        project: project.into(),
        target,
        fences,
    })
}

impl PreparedConnection {
    pub async fn apply_connection(
        self,
        db: &mut PgConnection,
        method: &str,
        subject: Subject<'_>,
    ) -> std::result::Result<TransactionWork<Value>, ReadError> {
        let Subject::Owner { .. } = subject else {
            return Err(Fault::code("FORBIDDEN").into());
        };
        let actor = subject.actor();
        let project = &self.project;
        let address = &self.target;
        ensure_single_project(db, project, &address.session).await?;
        let triage_fences = triages::lock_session_work(db, &address.session, Some(project)).await?;
        ensure_single_project(db, project, &address.session).await?;
        let state = transition::lock_target(db, project, address).await?;
        if !address
            .namespaces(db, project)
            .await?
            .is_subset(&self.fences.storage)
        {
            return Err(retry_discovery(db).await.into());
        }
        let result = match method {
            "connection_allow" => transition::allow(db, project, address, &actor, state).await?,
            "connection_revoke" => {
                transition::revoke(db, project, address, &actor, state, &triage_fences).await?
            }
            _ => return Err(Error::InvalidInput.into()),
        };
        Ok(result)
    }
}

async fn ensure_single_project(db: &mut PgConnection, project: &str, session: &str) -> Result<()> {
    let foreign: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM checklist.session_projects WHERE session_id=$1 AND project_id<>$2 AND status='active'
          UNION ALL SELECT FROM checklist.project_grants WHERE issuer_id=$1 AND project_id<>$2 AND revoked_at IS NULL
          UNION ALL SELECT FROM checklist.attempts WHERE session_id=$1 AND project_id<>$2 AND state='active'
          UNION ALL SELECT FROM checklist.triage_orchestrations WHERE session_id=$1 AND project_id<>$2 AND ended_at IS NULL)",
    ).bind(session).bind(project).fetch_one(db).await?;
    if foreign {
        return Err(Fault::code("SESSION_TARGET_CHANGED"));
    }
    Ok(())
}

fn receipt(
    project: &str,
    target: &Address,
    actor: &Actor,
    kind: &str,
    data: Value,
    mut events: Vec<EventDraft>,
) -> TransactionWork<Value> {
    events.push(actor.event(
        project,
        (&target.session, "session"),
        kind,
        target.revision + 1,
        json!({"task_id":target.task,"session_id":target.session}),
    ));
    TransactionWork {
        events,
        ..TransactionWork::new(data)
    }
}
