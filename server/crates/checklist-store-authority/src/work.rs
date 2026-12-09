//! Work command fragments. The caller owns admission, transaction commit, receipt
//! encoding and event publication. Acquire the work fences before issuer/command locks.

mod apply;
mod attempts;
mod claims;
mod closure;
mod connection_access;
mod reservations;
mod session_release;
mod transfers;

pub use apply::{FrozenClaim, apply, apply_frozen_claim};
pub use attempts::{attempt_history, implementation_contributors, rotate_replayed_claim};
pub use closure::{
    ClosureBasis, NativeClosure, PreparedClosure, prepare_closure, reconcile_closure,
};
pub use connection_access::{CONNECTION_ACCESS, PreparedConnection, prepare_connection};

use crate::{
    events::EventDraft,
    projects::{Actor, Fault, ReadError, id},
    tickets, triages,
};
use checklist_domain::{
    authority::{Lane, VerifiedFiles},
    triages::WorkEvent,
};
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeSet;
use uuid::Uuid;

type Result<T> = std::result::Result<T, Fault>;

/// Supply an agent from authenticated command admission, or the signed owner
/// attribution already verified by the signed owner route.
/// Neither variant is parsed from work arguments.
pub enum Subject<'a> {
    Agent {
        session: &'a str,
        principal: &'a str,
        generation: i64,
    },
    Owner {
        principal: &'a str,
        proof: Uuid,
    },
}

impl Subject<'_> {
    fn actor(&self) -> Actor {
        let (principal, issuer, generation, proof) = match self {
            Self::Agent {
                session,
                principal,
                generation,
            } => (*principal, *session, *generation, None),
            Self::Owner { principal, proof } => (*principal, "", 0, Some(*proof)),
        };
        Actor {
            principal: principal.into(),
            issuer: issuer.into(),
            generation,
            proof,
            key_version: 0,
            command_id: String::new(),
        }
    }
}

#[derive(Clone, sqlx::FromRow)]
struct Binding {
    session: String,
    principal: String,
    generation: i64,
    provider: String,
    installation: String,
    domain: String,
    workspace: String,
    workspace_revision: i64,
    root_fingerprint: Vec<u8>,
    roles: Value,
}

async fn binding(db: &mut PgConnection, project: &str, session: &str) -> Result<Binding> {
    // Pin the enrolled issuer, session, scoped grant and broker workspace.
    sqlx::query_as(
        r#"SELECT s.id::text AS session, s.principal::text, s.authorization_generation::bigint AS generation,
         s.provider, s.native_installation::text AS installation, w.binding_scope::text AS domain,
         w.id::text AS workspace, w.revision::bigint AS workspace_revision, w.root_fingerprint::bytea,
         -- Owner decision, 6 December 2026: a full worker session holds every agent role.
         CASE WHEN b.attestation->'roles' ? 'worker'
           AND COALESCE(b.owner_capabilities,b.attestation->'capabilities')='["full"]'::jsonb
           AND g.capabilities='["full"]'::jsonb AND wc.capabilities='["full"]'::jsonb
           THEN (b.attestation->'roles')||'["reviewer","orchestrator"]'::jsonb
           ELSE b.attestation->'roles' END AS roles
         FROM checklist.sessions s
         JOIN checklist.issuer_bindings i ON i.id=s.id
         JOIN checklist.session_projects sp ON sp.session_id=s.id AND sp.project_id=$1
         JOIN checklist.project_grants g ON g.issuer_id=s.id AND g.project_id=sp.project_id
         JOIN checklist.identity_broker_sessions b ON b.session_id=s.id
         JOIN checklist.workspace_grants w ON w.id=sp.workspace_id AND w.id=g.workspace_id
           AND w.id=b.workspace_id AND w.project_id=sp.project_id
         JOIN checklist.identity_workspace_capabilities wc ON wc.workspace_id=w.id
         JOIN checklist.issuer_bindings m ON m.id=s.machine_id AND m.id=w.machine_id
         JOIN checklist.project_grants mg ON mg.project_id=w.project_id AND mg.issuer_id=m.id
         WHERE s.id=$2 AND s.state IN ('active','connected') AND s.ended_at IS NULL
           AND s.native_installation IS NOT NULL AND s.native_conversation_id IS NOT NULL
           AND i.kind='agent_session' AND i.generation=s.authorization_generation AND i.principal=s.principal
           AND sp.status='active' AND sp.generation=s.authorization_generation
           AND m.generation=b.machine_generation AND w.revision=b.workspace_revision
           AND mg.generation=b.machine_grant_generation
           AND i.revoked_at IS NULL AND m.revoked_at IS NULL AND g.revoked_at IS NULL
           AND w.revoked_at IS NULL AND mg.revoked_at IS NULL AND w.permission='write'
         FOR SHARE OF s,i,sp,g,w,wc,b,m,mg"#,
    )
    .bind(project).bind(session).fetch_optional(db).await?
    .ok_or_else(|| Fault::code("UNVERIFIED_SESSION"))
}

#[derive(Clone)]
struct FenceSet {
    projects: BTreeSet<String>,
    storage: BTreeSet<String>,
}

impl FenceSet {
    async fn lock(&self, db: &mut PgConnection) -> Result<()> {
        for storage in &self.storage {
            let found: Option<String> = sqlx::query_scalar(
                "SELECT id::text FROM checklist.reservation_storage WHERE id=$1 FOR UPDATE",
            )
            .bind(storage)
            .fetch_optional(&mut *db)
            .await?;
            if found.is_none() {
                return Err(Fault::code("FILE_ACCESS_REQUIRED"));
            }
        }
        sqlx::query("SELECT index_ready FROM checklist.epic_reference_fence FOR SHARE")
            .execute(&mut *db)
            .await?;
        for project in &self.projects {
            checklist_store_core::lock_project_work(db, project).await?;
        }
        Ok(())
    }
}

async fn retry_discovery(db: &mut PgConnection) -> Fault {
    match sqlx::query(
        "DO $$ BEGIN RAISE EXCEPTION USING ERRCODE='40001',
        MESSAGE='Work authority lock set changed'; END $$",
    )
    .execute(db)
    .await
    {
        Err(error) => error.into(),
        Ok(_) => Error::Conflict.into(),
    }
}

/// Keep this value on the transaction that acquired its locks.
pub struct Prepared {
    project: String,
    task: String,
    fences: FenceSet,
}

async fn task_for_command(
    db: &mut PgConnection,
    method: &str,
    p: &str,
    args: &Value,
) -> Result<String> {
    if matches!(
        method,
        "work_claim" | "work_claim_recover" | "work_takeover" | "work_recover"
    ) {
        let ticket = match args.get("task_id") {
            Some(task) => tickets::raw(db, p, id(task)?).await?,
            None => {
                tickets::task_ref(
                    db,
                    p,
                    checklist_store_projects::string(&args["key"], 4000, false)?,
                )
                .await?
            }
        };
        return Ok(id(&ticket["id"])?.into());
    }
    if matches!(method, "work_child_accept" | "work_handoff_accept") {
        return Ok(transfers::offer(db, p, method, args).await?.task);
    }
    Ok(attempts::load(db, p, id(&args["attempt_id"])?).await?.task)
}

async fn namespaces(db: &mut PgConnection, project: &str, task: &str) -> Result<BTreeSet<String>> {
    Ok(sqlx::query_scalar(
        "SELECT DISTINCT r.storage_id::text FROM checklist.reservations r JOIN checklist.attempts a
         ON a.project_id=r.project_id AND a.id=r.attempt_id
         WHERE r.project_id=$1 AND a.task_id=$2 AND a.state='active'
           AND r.released_at IS NULL AND r.storage_id IS NOT NULL",
    )
    .bind(project)
    .bind(task)
    .fetch_all(db)
    .await?
    .into_iter()
    .collect())
}

fn add_proof_storage(storage: &mut BTreeSet<String>, proof: Option<&VerifiedFiles>) {
    if let Some(proof) = proof {
        storage.extend(proof.files().iter().map(|file| file.storage_id.clone()));
    }
}

pub async fn prepare(
    db: &mut PgConnection,
    method: &str,
    project: &str,
    args: &Value,
    proof: Option<&VerifiedFiles>,
) -> std::result::Result<Prepared, ReadError> {
    Ok(prepare_inner(db, method, project, args, proof).await?)
}

async fn prepare_inner(
    db: &mut PgConnection,
    method: &str,
    project: &str,
    args: &Value,
    proof: Option<&VerifiedFiles>,
) -> Result<Prepared> {
    let task = task_for_command(db, method, project, args).await?;
    let mut storage = namespaces(db, project, &task).await?;
    add_proof_storage(&mut storage, proof);
    let fences = FenceSet {
        projects: BTreeSet::from([project.into()]),
        storage,
    };
    fences.lock(db).await?;
    Ok(Prepared {
        project: project.into(),
        task,
        fences,
    })
}

/// Prepare all original frozen claims before acquiring any project or issuer
/// lock. The caller applies them in one transaction and publishes one receipt.
pub async fn prepare_frozen_batch(
    db: &mut PgConnection,
    project: &str,
    members: &[(&Value, Option<&VerifiedFiles>)],
) -> std::result::Result<Vec<Prepared>, ReadError> {
    Ok(prepare_batch(db, project, members).await?)
}

async fn prepare_batch(
    db: &mut PgConnection,
    project: &str,
    members: &[(&Value, Option<&VerifiedFiles>)],
) -> Result<Vec<Prepared>> {
    let mut selected = BTreeSet::new();
    let mut order = Vec::with_capacity(members.len());
    let mut storage = BTreeSet::new();
    for (args, proof) in members {
        let task = task_for_command(db, "work_claim", project, args).await?;
        if !selected.insert(task.clone()) {
            return Err(Fault::code("INVALID_INPUT"));
        }
        storage.extend(namespaces(db, project, &task).await?);
        add_proof_storage(&mut storage, *proof);
        order.push(task);
    }
    let fences = FenceSet {
        projects: BTreeSet::from([project.into()]),
        storage,
    };
    fences.lock(db).await?;
    Ok(order
        .into_iter()
        .map(|task| Prepared {
            project: project.into(),
            task,
            fences: fences.clone(),
        })
        .collect())
}

#[derive(Clone, Copy)]
struct StoreGeneration {
    incarnation: Uuid,
    epoch: i64,
}

impl StoreGeneration {
    async fn read(db: &mut PgConnection) -> Result<Self> {
        let (incarnation, epoch) = sqlx::query_as(
            "SELECT incarnation, authority_epoch::bigint FROM checklist.installation WHERE singleton",
        ).fetch_one(db).await?;
        Ok(Self { incarnation, epoch })
    }
}

impl Binding {
    fn holds(&self, attempt: &attempts::Attempt) -> bool {
        attempt.session.as_deref() == Some(&self.session)
            && attempt.principal.as_deref() == Some(&self.principal)
    }
}

struct Work<'a> {
    project: &'a str,
    task: &'a str,
    actor: Actor,
    binding: Option<Binding>,
    generation: StoreGeneration,
    ticket: Value,
    assigned_owner: bool,
    settings: Value,
    events: Vec<EventDraft>,
}

impl Work<'_> {
    fn event(&mut self, kind: &str, revision: i64, data: Value) {
        self.events.push(
            self.actor
                .event(self.project, (self.task, "task"), kind, revision, data),
        );
    }

    fn worker(&self) -> Result<&Binding> {
        self.binding
            .as_ref()
            .ok_or_else(|| Fault::code("FORBIDDEN"))
    }

    fn attribution(&self) -> triages::WorkAttribution<'_> {
        triages::WorkAttribution {
            principal: &self.actor.principal,
            session: self
                .binding
                .as_ref()
                .map(|b| (b.session.as_str(), b.generation)),
            owner_proof: self.actor.proof,
        }
    }

    async fn reconcile(&mut self, db: &mut PgConnection, event: WorkEvent<'_>) -> Result<()> {
        let (_, events) =
            triages::reconcile_work(db, self.project, self.task, event, self.attribution()).await?;
        self.events.extend(events);
        Ok(())
    }

    async fn point_ticket(
        &mut self,
        db: &mut PgConnection,
        old: Option<&str>,
        next: Option<&str>,
        category: Option<&str>,
    ) -> Result<i64> {
        let status: Option<String> = match category {
            Some(category) => Some(sqlx::query_scalar(
                "SELECT id::text FROM checklist.statuses WHERE project_id=$1 AND category=$2 AND NOT retired
                 ORDER BY sort_order,id LIMIT 1",
            ).bind(self.project).bind(category).fetch_optional(&mut *db).await?
              .ok_or_else(|| Fault::code("INVALID_TRANSITION"))?),
            None => None,
        };
        let rev: i64 = sqlx::query_scalar(
            "UPDATE checklist.tickets SET active_attempt_id=$3,status_id=COALESCE($4,status_id),
             details=CASE WHEN $5 THEN details-'release_hold' ELSE details END,
             revision=revision+1,updated_at=statement_timestamp()
             WHERE project_id=$1 AND id=$2 AND active_attempt_id IS NOT DISTINCT FROM $6
             AND revision=$7 RETURNING revision::bigint",
        )
        .bind(self.project)
        .bind(self.task)
        .bind(next)
        .bind(status)
        .bind(category == Some("active") && old.is_none())
        .bind(old)
        .bind(self.ticket["revision"].as_i64().ok_or(Error::Conflict)?)
        .fetch_optional(&mut *db)
        .await?
        .ok_or(Error::Conflict)?;
        self.ticket = tickets::raw(db, self.project, self.task).await?;
        Ok(rev)
    }
}

/// Original selected attempt from the internal batch dispatch. No request DTO
/// accepts this data. The stored batch and dispatch are checked before admission.
fn lane_input(args: &Value) -> Result<Option<Vec<Lane>>> {
    args.get("lane_scopes")
        .map(|value| {
            serde_json::from_value(value.clone()).map_err(|_| Fault::code("INVALID_INPUT"))
        })
        .transpose()
}

fn required_text<'a>(args: &'a Value, key: &str, max: usize) -> Result<&'a str> {
    Ok(checklist_store_projects::string(&args[key], max, false)?.trim())
}

fn arg_revision(args: &Value, ticket: &Value) -> Result<()> {
    checklist_store_projects::revision(args, ticket["revision"].as_i64().ok_or(Error::Conflict)?)
}

fn scope_input(
    args: &Value,
    proof: Option<&VerifiedFiles>,
    previous: checklist_domain::authority::Scopes,
) -> Result<checklist_domain::authority::Scopes> {
    use checklist_domain::authority::Scopes;
    let files = match proof {
        Some(proof) => proof.files().to_vec(),
        None if args.get("file_scopes").is_some() => Vec::new(),
        None => previous.files,
    };
    let scopes = Scopes {
        files,
        lanes: lane_input(args)?.unwrap_or(previous.lanes),
    };
    scopes.validate().map_err(Fault::code)?;
    Ok(scopes)
}

fn details_map(value: &Value) -> Value {
    value
        .as_object()
        .map_or_else(|| json!({}), |map| json!(map))
}
