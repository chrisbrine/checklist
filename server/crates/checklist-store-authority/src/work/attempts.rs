use super::{Binding, Result, StoreGeneration, Work};
use crate::projects::{Fault, ReadError, id, new_id};
use checklist_domain::authority::{Access, FileScope, Lane, Scopes};
use checklist_store_claim_stale::review_claim::binding_details_match;
use checklist_store_core::Error;
use ring::{digest, hmac};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeSet;
use uuid::Uuid;

#[derive(Clone, Debug, sqlx::FromRow)]
pub(super) struct Attempt {
    pub id: String,
    pub task: String,
    pub session: Option<String>,
    pub principal: Option<String>,
    pub generation: Option<i64>,
    pub incarnation: Option<Uuid>,
    pub authority_epoch: Option<i64>,
    pub token_verifier: Option<Vec<u8>>,
    pub phase: String,
    pub state: String,
    pub revision: i64,
    pub parent: Option<String>,
    pub request: Option<String>,
    pub manifest: Option<String>,
    pub gate: Option<String>,
    pub policy_revision: Option<i64>,
    pub details: Value,
}

// load/descendants format per call: this crate is at its 5,000-line cap (CL-684).
const COLUMNS: &str = "id::text,task_id::text AS task,session_id::text AS session,principal::text,
    authorization_generation::bigint AS generation,authority_incarnation AS incarnation,
    authority_epoch::bigint,token_verifier::bytea,phase,state,revision::bigint,
    parent_attempt_id::text AS parent, review_request_id::text AS request, manifest_id::text AS manifest,
    gate, policy_revision::bigint, details";

pub(super) async fn load(db: &mut PgConnection, project: &str, attempt: &str) -> Result<Attempt> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM checklist.attempts WHERE project_id=$1 AND id=$2",
    )))
    .bind(project)
    .bind(attempt)
    .fetch_optional(db)
    .await?
    .ok_or_else(|| Fault::code("NOT_FOUND"))
}

pub(super) async fn descendants(
    db: &mut PgConnection,
    project: &str,
    root: &Attempt,
) -> Result<Vec<Attempt>> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "WITH RECURSIVE descendants AS (
           SELECT a.* FROM checklist.attempts a
             WHERE project_id=$1 AND task_id=$2 AND parent_attempt_id=$3 AND state='active'
           UNION
           SELECT a.* FROM descendants d JOIN checklist.attempts a ON a.parent_attempt_id=d.id
             AND a.project_id=$1 AND a.task_id=$2 AND a.state='active')
         SELECT {COLUMNS} FROM descendants ORDER BY id COLLATE \"C\"",
    )))
    .bind(project)
    .bind(&root.task)
    .bind(&root.id)
    .fetch_all(db)
    .await?)
}

impl Attempt {
    pub(super) fn same_store(&self, store: StoreGeneration) -> bool {
        self.incarnation == Some(store.incarnation) && self.authority_epoch == Some(store.epoch)
    }

    pub(super) fn bound_to(&self, b: &Binding) -> bool {
        let d = (&b.installation[..], &b.domain[..], &b.workspace[..]);
        b.holds(self)
            && self.generation == Some(b.generation)
            && binding_details_match(&self.details, (d.0, d.1, d.2, b.workspace_revision))
    }

    pub(super) fn policy_current(&self) -> Result<()> {
        self.policy_authorized()?;
        if !self.details["pending_policy_revision"].is_null() {
            return Err(Fault::policy_ack_required(&self.details));
        }
        Ok(())
    }

    fn policy_authorized(&self) -> Result<()> {
        if self.details["policy_authority_revoked"] == true {
            return Err(Fault::code("POLICY_DENIED"));
        }
        Ok(())
    }

    pub(super) fn view(&self, project: &str, scopes: &Scopes) -> Value {
        let mut data = super::details_map(&self.details);
        for key in [
            "claim_token",
            "token_hash",
            "token_verifier",
            "incarnation",
            "authority_epoch",
        ] {
            data.as_object_mut().expect("object").remove(key);
        }
        data.as_object_mut().expect("object").extend(
            json!({
                "id":self.id, "project_id":project, "task_id":self.task,
                "session_id":self.session, "principal":self.principal,
                "session_authorization_generation":self.generation, "phase":self.phase,
                "state":self.state, "revision":self.revision, "parent_attempt_id":self.parent,
                "review_request_id":self.request, "manifest_id":self.manifest, "gate":self.gate,
                "policy_revision":self.policy_revision,
                "file_scopes":scopes.files.iter().map(|s| json!({
                    "path":s.canonical_path,"canonical_key":s.canonical_path,
                    "declared_path":s.declared_path,"access":s.access,
                })).collect::<Vec<_>>(),
                "lane_scopes":scopes.lanes
            })
            .as_object()
            .expect("object")
            .clone(),
        );
        data
    }
}

fn verifier_key(token: &str) -> hmac::Key {
    hmac::Key::new(hmac::HMAC_SHA256, token.as_bytes())
}

const TOKEN_CONTEXT: &[u8] = b"checklist.work.claim.v1";

fn token() -> (String, Vec<u8>) {
    let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let verifier = hmac::sign(&verifier_key(&token), TOKEN_CONTEXT)
        .as_ref()
        .to_vec();
    (token, verifier)
}

pub(super) async fn authenticate(
    db: &mut PgConnection,
    work: &Work<'_>,
    args: &Value,
) -> Result<Attempt> {
    let attempt = load(db, work.project, id(&args["attempt_id"])?).await?;
    let caller = match &work.binding {
        Some(binding) => attempt.bound_to(binding),
        None => {
            attempt.session.is_none() && attempt.principal.as_deref() == Some(&work.actor.principal)
        }
    };
    let tok = checklist_store_core::effective_claim_token(args["claim_token"].as_str(), work.binding.is_none());
    let verified = match (tok.as_deref(), &attempt.token_verifier) {
        (Some(raw), Some(v)) if raw.len() == 64 => hmac::verify(&verifier_key(raw), TOKEN_CONTEXT, v).is_ok(),
        _ => false,
    };
    if !caller || !verified || attempt.state != "active" || !attempt.same_store(work.generation) {
        return Err(super::claims::stale_for_attempt(db, work, &attempt).await?);
    }
    Ok(attempt)
}

pub(super) async fn live_ancestors(
    db: &mut PgConnection,
    work: &Work<'_>,
    attempt: &Attempt,
) -> Result<Vec<Attempt>> {
    let mut parent = attempt.parent.clone();
    let mut visited = BTreeSet::from([attempt.id.clone()]);
    let mut ancestors = Vec::new();
    while let Some(id) = parent {
        if !visited.insert(id.clone()) || ancestors.len() >= 32 {
            return Err(Fault::code("STALE_CLAIM"));
        }
        let ancestor = load(db, work.project, &id).await?;
        live_for_transfer(db, work, &ancestor).await?;
        parent = ancestor.parent.clone();
        ancestors.push(ancestor);
    }
    Ok(ancestors)
}

pub(super) async fn live_for_transfer(
    db: &mut PgConnection,
    work: &Work<'_>,
    attempt: &Attempt,
) -> Result<()> {
    if attempt.state != "active" || !attempt.same_store(work.generation) {
        return Err(Fault::code("STALE_CLAIM"));
    }
    let session = attempt
        .session
        .as_deref()
        .ok_or_else(|| Fault::code("STALE_CLAIM"))?;
    let holder = match super::binding(db, work.project, session).await {
        Err(Fault::Rule(..)) => return Err(Fault::code("STALE_CLAIM")),
        result => result?,
    };
    if !attempt.bound_to(&holder) {
        return Err(Fault::code("STALE_CLAIM"));
    }
    attempt.policy_current()?;
    super::claims::eligible(work, &holder, &attempt.phase)?;
    Ok(())
}

pub(super) fn fresh(
    work: &Work<'_>,
    phase: &str,
    parent: Option<String>,
    mut details: Value,
) -> Attempt {
    let (session, generation) = work.binding.as_ref().map_or((None, None), |b| {
        details["installation"] = json!(b.installation);
        details["execution_domain"] = json!(b.domain);
        details["workspace_id"] = json!(b.workspace);
        details["workspace_revision"] = json!(b.workspace_revision);
        (Some(b.session.clone()), Some(b.generation))
    });
    Attempt {
        id: new_id(),
        task: work.task.into(),
        session,
        generation,
        principal: Some(work.actor.principal.clone()),
        incarnation: Some(work.generation.incarnation),
        authority_epoch: Some(work.generation.epoch),
        token_verifier: None,
        phase: phase.into(),
        state: "active".into(),
        revision: 1,
        parent,
        request: None,
        manifest: None,
        gate: None,
        policy_revision: work.settings["policy_revision"].as_i64(),
        details,
    }
}

pub(super) async fn insert(
    db: &mut PgConnection,
    project: &str,
    attempt: &Attempt,
) -> Result<String> {
    let (raw, verify) = token();
    sqlx::query(
        "INSERT INTO checklist.attempts(project_id,id,revision,task_id,session_id,principal,phase,state,
           authorization_generation,token_verifier,token_epoch,parent_attempt_id,review_request_id,manifest_id,gate,
           policy_revision,started_at,health_progress_at,details,authority_incarnation,authority_epoch)
         VALUES ($1,$2,1,$3,$4,$5,$6,'active',$7,$8,1,$9,$10,$11,$12,$13,statement_timestamp(),
           statement_timestamp(),$14,$15,$16)",
    ).bind(project).bind(&attempt.id).bind(&attempt.task).bind(&attempt.session).bind(&attempt.principal)
     .bind(&attempt.phase).bind(attempt.generation).bind(verify).bind(&attempt.parent)
     .bind(&attempt.request).bind(&attempt.manifest).bind(&attempt.gate).bind(attempt.policy_revision)
     .bind(&attempt.details).bind(attempt.incarnation).bind(attempt.authority_epoch)
     .execute(db).await?;
    Ok(raw)
}

pub(super) async fn rotate(
    db: &mut PgConnection,
    project: &str,
    attempt: &Attempt,
) -> Result<String> {
    let (raw, verify) = token();
    let changed = sqlx::query(
        "UPDATE checklist.attempts SET token_verifier=$4, token_epoch=token_epoch+1
         WHERE project_id=$1 AND id=$2 AND revision=$3 AND state='active'",
    )
    .bind(project)
    .bind(&attempt.id)
    .bind(attempt.revision)
    .bind(verify)
    .execute(db)
    .await?;
    if changed.rows_affected() != 1 {
        return Err(Error::Conflict.into());
    }
    Ok(raw)
}

pub(super) async fn finish(
    db: &mut PgConnection,
    project: &str,
    attempt: &Attempt,
    state: &str,
    details: &Value,
) -> Result<()> {
    let changed = sqlx::query(
        "WITH ended AS (
           UPDATE checklist.attempts SET state=$4, revision=revision+1, ended_at=clock_timestamp(),
           token_verifier=NULL, token_epoch=token_epoch+1, details=details || $5::jsonb
           WHERE project_id=$1 AND id=$2 AND revision=$3 AND state='active' RETURNING ended_at
         ), released AS (
           UPDATE checklist.reservations SET released_at=ended.ended_at FROM ended
           WHERE project_id=$1 AND attempt_id=$2 AND released_at IS NULL
         ) SELECT 1 FROM ended",
    )
    .bind(project)
    .bind(&attempt.id)
    .bind(attempt.revision)
    .bind(state)
    .bind(details)
    .fetch_optional(db)
    .await?;
    if changed.is_none() {
        return Err(Error::Conflict.into());
    }
    Ok(())
}

pub(super) async fn scopes(
    db: &mut PgConnection,
    project: &str,
    attempt: &str,
    ended: bool,
) -> Result<Scopes> {
    #[derive(sqlx::FromRow)]
    struct Row {
        storage: Option<String>,
        canonical_path: Option<String>,
        declared_path: Option<String>,
        permission: String,
        lane: Option<String>,
        units: Option<i32>,
        lane_parent_valid: bool,
    }
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT r.storage_id::text AS storage,r.canonical_path,r.declared_path,r.permission,
          r.lane_id AS lane,r.units,r.parent_attempt_id IS NOT DISTINCT FROM a.parent_attempt_id AS lane_parent_valid
         FROM checklist.reservations r JOIN checklist.attempts a
           ON a.project_id=r.project_id AND a.id=r.attempt_id
         WHERE r.project_id=$1 AND r.attempt_id=$2
           AND (r.released_at IS NULL OR ($3 AND r.released_at=a.ended_at)) ORDER BY ordinal",
    ).bind(project).bind(attempt).bind(ended).fetch_all(db).await?;
    let mut out = Scopes::default();
    for r in rows {
        if r.permission == "reserve" {
            if !r.lane_parent_valid {
                return Err(Error::Conflict.into());
            }
            out.lanes.push(Lane {
                lane_id: r.lane.ok_or(Error::Conflict)?,
                units: r.units.ok_or(Error::Conflict)?,
            });
        } else {
            out.files.push(FileScope {
                storage_id: r.storage.ok_or(Error::Conflict)?,
                canonical_path: r.canonical_path.ok_or(Error::Conflict)?,
                declared_path: r.declared_path.ok_or(Error::Conflict)?,
                access: if r.permission == "write" {
                    Access::Write
                } else {
                    Access::Read
                },
            });
        }
    }
    Ok(out)
}

pub(super) async fn require_no_writable_children(
    db: &mut PgConnection,
    project: &str,
    attempt: &Attempt,
) -> Result<()> {
    for child in descendants(db, project, attempt).await? {
        if scopes(db, project, &child.id, false).await?.writable() {
            return Err(Fault::code("CHILD_WRITERS_ACTIVE"));
        }
    }
    Ok(())
}

pub(super) async fn source_runs(
    db: &mut PgConnection,
    project: &str,
    attempt: &str,
) -> Result<Vec<(String, i64)>> {
    Ok(sqlx::query_as(
        "SELECT id::text,revision::bigint FROM checklist.workflow_records
         WHERE project_id=$1 AND family='source_execution' AND parent_id=$2
           AND (state IN ('queued','running','interrupted') OR details->'process_stop_unverified'='true'::jsonb)
         ORDER BY id FOR UPDATE",
    ).bind(project).bind(attempt).fetch_all(db).await?)
}

pub(super) async fn require_no_source(
    db: &mut PgConnection,
    project: &str,
    attempt: &Attempt,
) -> Result<()> {
    if !source_runs(db, project, &attempt.id).await?.is_empty() {
        return Err(Fault::code("SOURCE_EXECUTION_ACTIVE"));
    }
    Ok(())
}

/// Historical paths are returned without touching their old root or giving them a namespace.
pub async fn attempt_history(
    db: &mut PgConnection,
    project: &str,
    attempt: &str,
) -> std::result::Result<Value, ReadError> {
    Ok(history(db, project, attempt).await?)
}

async fn history(db: &mut PgConnection, project: &str, attempt: &str) -> Result<Value> {
    let record = load(db, project, attempt).await?;
    let live = scopes(db, project, attempt, record.state != "active").await?;
    let mut reply = record.view(project, &live);
    let historical: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('path',canonical_path,'canonical_key',canonical_path,
         'declared_path',declared_path,'access',permission)
         FROM checklist.historical_file_scopes WHERE project_id=$1 AND attempt_id=$2 ORDER BY ordinal",
    ).bind(project).bind(attempt).fetch_all(db).await?;
    if !historical.is_empty() && live.files.is_empty() {
        reply["file_scopes"] = json!(historical);
    }
    Ok(reply)
}

/// The review package pins these exact implementation identities, including accepted children.
pub async fn implementation_contributors(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> std::result::Result<Vec<Value>, Error> {
    Ok(sqlx::query_scalar(
        "SELECT jsonb_strip_nulls(jsonb_build_object('attempt_id',id,'principal',principal,'session_id',session_id,
         'session_authorization_generation',authorization_generation,'parent_attempt_id',parent_attempt_id,
         'installation',details->'installation','execution_domain',details->'execution_domain'))
         FROM checklist.attempts WHERE project_id=$1 AND task_id=$2 AND phase='implementation'
         ORDER BY started_at NULLS FIRST,id",
    ).bind(project).bind(task).fetch_all(db).await?)
}

pub(super) fn path_hash(path: &str) -> Vec<u8> {
    digest::digest(&digest::SHA256, path.as_bytes())
        .as_ref()
        .to_vec()
}

/// A replay may remint only the authenticated holder's exact still-live
/// attempt. Call after authoritative receipt/digest verification and take the
/// standard project fence before issuer locks. Ended outcomes remain readable.
pub async fn rotate_replayed_claim(
    db: &mut PgConnection,
    project: &str,
    attempt: &str,
    subject: &super::Subject<'_>,
) -> std::result::Result<Option<String>, ReadError> {
    let attempt = load(db, project, attempt).await?;
    let store = StoreGeneration::read(db).await?;
    if attempt.state != "active" || !attempt.same_store(store) {
        return Ok(None);
    }
    let bound = match subject {
        super::Subject::Agent {
            session,
            principal,
            generation,
        } => {
            let binding = super::binding(db, project, session).await?;
            binding.generation == *generation
                && binding.principal == *principal
                && attempt.bound_to(&binding)
        }
        super::Subject::Owner { principal, .. } => {
            attempt.session.is_none() && attempt.principal.as_deref() == Some(*principal)
        }
    };
    if !bound {
        return Ok(None);
    }
    if attempt.parent.is_none()
        && checklist_store_tickets::raw(db, project, &attempt.task).await?["active_attempt_id"]
            .as_str()
            != Some(attempt.id.as_str())
    {
        return Ok(None);
    }
    // The holder needs the token to checkpoint and acknowledge pending policy.
    attempt.policy_authorized()?;
    Ok(Some(rotate(db, project, &attempt).await?))
}
