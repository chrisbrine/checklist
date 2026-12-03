//! Reconciles a positively verified native closure. No public JSON route can
//! construct this input. The broker owns signature, process and registry checks.
mod projects;
mod session;
use crate::events::EventDraft;

use super::{
    FenceSet, Result, StoreGeneration, Work, attempts, claims, namespaces, retry_discovery,
};
use crate::{
    admission::TransactionWork,
    projects::{Actor, Fault, ReadError, new_id, project},
    tickets, triages,
};
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy)]
pub enum ClosureBasis<'a> {
    ProcessAndRegistry { registry_state: &'a str },
    CodexAppRestart { replacement_domain: &'a str },
}

pub struct NativeClosure<'a> {
    pub project: &'a str,
    pub session: &'a str,
    pub generation: i64,
    pub installation: &'a str,
    pub domain: &'a str,
    pub provider: &'a str,
    pub process_state: &'a str,
    pub registry_digest: Option<&'a str>,
    pub basis: ClosureBasis<'a>,
}

pub struct PreparedClosure {
    fences: FenceSet,
}

async fn project_set(db: &mut PgConnection, proof: &NativeClosure<'_>) -> Result<BTreeSet<String>> {
    let projects = sqlx::query_scalar(
        "SELECT project_id::text FROM checklist.session_projects WHERE session_id=$1
         UNION SELECT project_id::text FROM checklist.attempts WHERE session_id=$1 AND state='active'
         UNION SELECT project_id::text FROM checklist.triage_orchestrations WHERE session_id=$1 AND ended_at IS NULL",
    ).bind(proof.session).fetch_all(db).await?;
    Ok(projects.into_iter().collect())
}

async fn storage_set(db: &mut PgConnection, proof: &NativeClosure<'_>) -> Result<BTreeSet<String>> {
    let tasks: Vec<(String, String)> = sqlx::query_as(
        "SELECT DISTINCT project_id::text,task_id::text FROM checklist.attempts
          WHERE session_id=$1 AND authorization_generation=$2 AND state='active'",
    )
    .bind(proof.session)
    .bind(proof.generation)
    .fetch_all(&mut *db)
    .await?;
    let mut storage = BTreeSet::new();
    for (project, task) in tasks {
        storage.extend(namespaces(db, &project, &task).await?);
    }
    Ok(storage)
}

pub async fn prepare_closure(
    db: &mut PgConnection,
    proof: &NativeClosure<'_>,
) -> std::result::Result<PreparedClosure, ReadError> {
    let projects = project_set(db, proof).await?;
    if !projects.contains(proof.project) {
        return Err(Fault::code("RECIPIENT_CHANGED").into());
    }
    let fences = FenceSet {
        projects,
        storage: storage_set(db, proof).await?,
    };
    fences.lock(db).await?;
    Ok(PreparedClosure { fences })
}

pub async fn reconcile_closure(
    db: &mut PgConnection,
    prepared: &PreparedClosure,
    proof: &NativeClosure<'_>,
) -> std::result::Result<TransactionWork<Value>, ReadError> {
    Ok(reconcile(db, prepared, proof).await?)
}

async fn reconcile(
    db: &mut PgConnection,
    prepared: &PreparedClosure,
    proof: &NativeClosure<'_>,
) -> Result<TransactionWork<Value>> {
    let basis = session::evidence(proof)?;
    let binding = session::binding(db, proof).await?;
    let projects = session::fences(db, prepared, proof).await?;
    let (first, reference) = session::reference(proof, &basis, &binding)?;
    let actor = session::actor();
    let mut events = Vec::new();
    if first {
        events.extend(session::end(db, proof, &binding, &basis, &reference, &actor).await?);
    }
    let store = StoreGeneration::read(db).await?;
    let closure = projects::ProjectClosure {
        proof,
        basis: &basis,
        reference: &reference,
        actor: &actor,
        store,
    };
    let mut all_released = Vec::new();
    let mut all_pending = Vec::new();
    for p in &projects {
        let outcome = closure.run(db, p).await?;
        all_released.extend(outcome.released);
        all_pending.extend(outcome.pending);
        events.extend(outcome.events);
    }
    if first {
        events.extend(session::end_triages(db, proof, &actor).await?);
    }
    let state = if all_pending.is_empty() {
        "released"
    } else {
        "release_pending"
    };
    sqlx::query(
        "UPDATE checklist.sessions SET details=details || jsonb_build_object('native_closure_state',$2::text)
          WHERE id=$1 AND details->>'native_closure_state' IS DISTINCT FROM $2",
    ).bind(proof.session).bind(state).execute(db).await?;
    let mut result = TransactionWork::new(json!({"session_id":proof.session,"state":"ended",
        "observation_ref":reference,"released_attempt_ids":all_released,"pending_attempt_ids":all_pending}));
    result.events = events;
    Ok(result)
}
