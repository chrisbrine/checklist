//! Reconciles a positively verified native closure. No public JSON route can
//! construct this input. The broker owns signature, process and registry checks.
use super::{
    FenceSet, Result, StoreGeneration, Work, attempts, claims, namespaces, retry_discovery,
};
use crate::{
    Error,
    admission::TransactionWork,
    projects::{Actor, Fault, ReadError, new_id, project},
    tickets, triages,
};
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
    let (basis, registry, replacement) = match proof.basis {
        ClosureBasis::ProcessAndRegistry { registry_state }
            if matches!(registry_state, "absent" | "replaced") =>
        {
            ("process_and_registry", registry_state, None)
        }
        ClosureBasis::CodexAppRestart { replacement_domain }
            if proof.provider == "codex"
                && replacement_domain.starts_with("codex:")
                && replacement_domain != proof.domain =>
        {
            (
                "codex_app_host_restart",
                "not_applicable",
                Some(replacement_domain),
            )
        }
        _ => return Err(Fault::code("NATIVE_CLOSURE_UNPROVEN")),
    };
    if proof.generation < 1 || !matches!(proof.process_state, "gone" | "replaced") {
        return Err(Fault::code("NATIVE_CLOSURE_UNPROVEN"));
    }
    // Serialize the exact native generation and respect owner disconnect.
    let prior: Option<(i64, String, Value, bool)> = sqlx::query_as(
        "SELECT s.authorization_generation::bigint,s.state,s.details::jsonb,i.revoked_at IS NOT NULL
         FROM checklist.issuer_bindings i JOIN checklist.sessions s ON s.id=i.id
         JOIN checklist.identity_broker_sessions b ON b.session_id=s.id
         WHERE s.id=$1 AND s.native_installation=$2 AND s.provider=$3 AND b.attestation->>'binding_scope'=$4
         AND i.generation=s.authorization_generation AND i.kind='agent_session'
         AND b.attestation->'roles' ? 'worker' FOR UPDATE OF i,s",
    ).bind(proof.session).bind(proof.installation).bind(proof.provider).bind(proof.domain)
      .fetch_optional(&mut *db).await?;
    let (current, state, details, already_revoked) =
        prior.ok_or_else(|| Fault::code("RECIPIENT_CHANGED"))?;
    let projects = project_set(db, proof).await?;
    if !projects.contains(proof.project)
        || !projects.is_subset(&prepared.fences.projects)
        || !storage_set(db, proof)
            .await?
            .is_subset(&prepared.fences.storage)
    {
        return Err(retry_discovery(db).await);
    }
    let first = state != "ended";
    let reference = if first {
        if current != proof.generation {
            return Err(Fault::code("RECIPIENT_CHANGED"));
        }
        new_id()
    } else {
        if details["native_closure_old_generation"] != proof.generation
            || details["native_closure_basis"] != basis
        {
            return Err(Fault::code("RECIPIENT_CHANGED"));
        }
        details["native_closure_ref"]
            .as_str()
            .ok_or(Error::Conflict)?
            .to_string()
    };

    let actor = Actor {
        principal: "checklist-native-lifecycle".into(),
        issuer: String::new(),
        generation: 0,
        proof: None,
        key_version: 0,
        command_id: String::new(),
    };
    let mut events = Vec::new();
    if first {
        sqlx::query(
            "UPDATE checklist.issuer_bindings SET generation=generation+1 WHERE id=$1 AND generation=$2",
        ).bind(proof.session).bind(current).execute(&mut *db).await?;
        let next = json!({"native_closure_ref":reference,"native_closure_old_generation":current,
            "native_closure_basis":basis,"owner_revoked":already_revoked || state == "revoked" || details["owner_revoked"] == true});
        sqlx::query(
            "UPDATE checklist.sessions SET authorization_generation=authorization_generation+1,
             state='ended',ended_at=statement_timestamp(),revision=revision+1,details=details || $2::jsonb WHERE id=$1",
        ).bind(proof.session).bind(next).execute(&mut *db).await?;
        sqlx::query(
            "UPDATE checklist.session_projects SET status='ended' WHERE session_id=$1 AND generation=$2",
        ).bind(proof.session).bind(current).execute(&mut *db).await?;
        // Retain queued/unknown outcomes for the old generation. Generation
        // checks prohibit their pickup or acknowledgment by a successor.
        events.push(actor.event(
            proof.project,
            proof.session,
            "session",
            "native_session_closed",
            current + 1,
            json!({"observation_ref":reference}),
        ));
    }
    let store = StoreGeneration::read(db).await?;
    let mut all_released = Vec::new();
    let mut all_pending = Vec::new();
    for p in &projects {
        let ids: Vec<String> = sqlx::query_scalar(
            "SELECT id::text FROM checklist.attempts WHERE project_id=$1 AND session_id=$2
              AND authorization_generation=$3 AND state='active' AND details->>'installation'=$4
              AND details->>'execution_domain'=$5 ORDER BY id",
        )
        .bind(p)
        .bind(proof.session)
        .bind(proof.generation)
        .bind(proof.installation)
        .bind(proof.domain)
        .fetch_all(&mut *db)
        .await?;
        let mut matched = BTreeMap::new();
        for id in ids {
            matched.insert(id.clone(), attempts::load(db, p, &id).await?);
        }
        let mut pending = Vec::new();
        let mut released = Vec::new();
        let mut remaining: BTreeSet<String> = matched.keys().cloned().collect();
        while !remaining.is_empty() {
            let parents: BTreeSet<&str> = remaining
                .iter()
                .filter_map(|id| matched[id].parent.as_deref())
                .collect();
            let leaves: Vec<String> = remaining
                .iter()
                .filter(|id| !parents.contains(id.as_str()))
                .cloned()
                .collect();
            if leaves.is_empty() {
                return Err(Error::Conflict.into());
            }
            for id in leaves {
                remaining.remove(&id);
                let attempt = &matched[&id];
                let blocker = if !attempt.same_store(store) {
                    Some("STALE_CLAIM")
                } else if !attempts::source_runs(db, p, &id).await?.is_empty() {
                    Some("SOURCE_EXECUTION_ACTIVE")
                } else {
                    match attempts::require_no_writable_children(db, p, attempt).await {
                        Err(Fault::Rule("CHILD_WRITERS_ACTIVE", _)) => Some("CHILD_WRITERS_ACTIVE"),
                        result => {
                            result?;
                            None
                        }
                    }
                };
                if let Some(blocker) = blocker {
                    let changed = sqlx::query(
                        "UPDATE checklist.attempts SET revision=revision+1,token_verifier=NULL,token_epoch=token_epoch+1,
                         details=details || jsonb_build_object('native_closure_pending',$3::text,'native_closure_blocker',$4::text)
                         WHERE project_id=$1 AND id=$2 AND details->>'native_closure_blocker' IS DISTINCT FROM $4",
                    ).bind(p).bind(&id).bind(&reference).bind(blocker).execute(&mut *db).await?;
                    if changed.rows_affected() == 1 {
                        events.push(actor.event(
                            p,
                            &attempt.task,
                            "task",
                            "native_closure_release_pending",
                            attempt.revision + 1,
                            json!({"attempt_id":id,"observation_ref":reference,"reason":blocker}),
                        ));
                    }
                    pending.push(id);
                    continue;
                }
                let mut work = Work {
                    project: p,
                    task: &attempt.task,
                    actor: actor.clone(),
                    binding: None,
                    generation: store,
                    ticket: tickets::raw(db, p, &attempt.task).await?,
                    assigned_owner: false,
                    settings: project(db, p).await?,
                    events: Vec::new(),
                };
                claims::finish_for_pickup(db, &mut work, attempt, "released", "queued",
                    &json!({"native_closure_ref":reference,"native_closure_pending":null,"native_closure_blocker":null,
                           "reason":"Verified native closure."})).await?;
                events.extend(work.events);
                events.push(actor.event(
                    p,
                    &attempt.task,
                    "task",
                    "work_released_native_closure",
                    work.ticket["revision"].as_i64().ok_or(Error::Conflict)?,
                    json!({"attempt_id":id,"observation_ref":reference}),
                ));
                released.push(id);
            }
        }
        if p == proof.project || !pending.is_empty() || !released.is_empty() {
            let state = if pending.is_empty() {
                "released"
            } else {
                "release_pending"
            };
            // A workflow row carries the durable observation and accumulates
            // released IDs on a retry. Use one canonical observation for resumption.
            let existing: Option<(String, Value)> = sqlx::query_as(
                "SELECT id::text,details::jsonb FROM checklist.workflow_records WHERE project_id=$1
                 AND parent_id=$2 AND family='native_closure' AND details->>'observation_ref'=$3",
            )
            .bind(p)
            .bind(proof.session)
            .bind(&reference)
            .fetch_optional(&mut *db)
            .await?;
            let mut saved = existing
                .as_ref()
                .and_then(|(_, v)| v["released_attempt_ids"].as_array())
                .cloned()
                .unwrap_or_default();
            saved.extend(released.iter().map(|id| json!(id)));
            let mut observation = existing.as_ref().map(|(_, details)| details.clone()).unwrap_or_else(|| json!({"observation_ref":reference,"old_authorization_generation":proof.generation,
                "installation":proof.installation,"execution_domain":proof.domain,"provider":proof.provider,
                "evidence_basis":basis,"process_state":proof.process_state,"registry_state":registry,
                "replacement_execution_domain":replacement,"registry_digest":proof.registry_digest,
                "released_attempt_ids":[],"pending_attempt_ids":[]}));
            observation["released_attempt_ids"] = json!(saved);
            observation["pending_attempt_ids"] = json!(pending);
            let id = existing
                .as_ref()
                .map(|(id, _)| id.clone())
                .unwrap_or_else(|| {
                    if p == proof.project {
                        reference.clone()
                    } else {
                        new_id()
                    }
                });
            sqlx::query(
                "INSERT INTO checklist.workflow_records(project_id,id,family,revision,parent_id,state,actor,created_at,details)
                 VALUES ($1,$2,'native_closure',1,$3,$4,$5,statement_timestamp(),$6)
                 ON CONFLICT(id) DO UPDATE SET revision=workflow_records.revision+1,state=excluded.state,
                   details=excluded.details WHERE workflow_records.state IS DISTINCT FROM excluded.state
                     OR workflow_records.details IS DISTINCT FROM excluded.details",
            ).bind(p).bind(id).bind(proof.session).bind(state).bind(&actor.principal).bind(observation).execute(&mut *db).await?;
        }
        all_released.extend(released);
        all_pending.extend(pending);
    }
    // 3B owns orchestration fencing. Both use the same already-held project
    // rows; preserve member intervals and only finish the exact orchestration.
    if first {
        let triage_fences = triages::lock_session_work(db, proof.session, None).await?;
        events.extend(
            triages::reconcile_session_authority(
                db,
                &triage_fences,
                triages::WorkAttribution {
                    principal: &actor.principal,
                    session: None,
                    owner_proof: None,
                },
                triages::SessionAuthorityChange::IssuerRevoked,
            )
            .await?,
        );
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
