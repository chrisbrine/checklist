//! Current review attempt bindings, claim tokens and claim transitions.
use checklist_store_core::Error;
use checklist_store_projects::{Actor, Fault, id};
use ring::hmac;
use serde_json::{Value, json};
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
    verifier: Option<Vec<u8>>,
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

pub async fn binding(db: &mut PgConnection, p: &str, session: &str) -> Result<Option<Binding>> {
    lookup(db, p, session, true).await
}

async fn lookup(
    db: &mut PgConnection,
    p: &str,
    session: &str,
    lock: bool,
) -> Result<Option<Binding>> {
    let mut query = String::from(
        r#"SELECT s.principal::text,s.authorization_generation::bigint AS generation,s.provider,
            s.native_installation::text AS installation,w.binding_scope::text AS domain,w.id::text AS workspace,
            w.revision::bigint AS workspace_revision,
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
         JOIN checklist.issuer_bindings machine ON machine.id=s.machine_id AND machine.id=w.machine_id
         JOIN checklist.project_grants mg ON mg.project_id=w.project_id AND mg.issuer_id=machine.id
         WHERE s.id=$2 AND s.state IN ('active','connected') AND s.ended_at IS NULL
            AND s.native_installation IS NOT NULL AND s.native_conversation_id IS NOT NULL
            AND i.kind='agent_session' AND i.principal=s.principal AND i.generation=s.authorization_generation
            AND sp.generation=s.authorization_generation AND sp.status='active'
            AND machine.generation=b.machine_generation AND w.revision=b.workspace_revision
            AND mg.generation=b.machine_grant_generation
            AND i.revoked_at IS NULL AND machine.revoked_at IS NULL AND g.revoked_at IS NULL
            AND mg.revoked_at IS NULL AND w.revoked_at IS NULL AND w.permission='write'"#,
    );
    if lock {
        query.push_str(" FOR SHARE OF s,i,sp,g,w,wc,b,machine,mg");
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
    project: &str,
    actor: &Actor,
    write: bool,
) -> Result<()> {
    if write {
        authorized(db, project, actor).await?;
    } else if actor.proof.is_none() {
        let live = lookup(db, project, &actor.issuer, false)
            .await?
            .ok_or_else(|| Fault::code("UNVERIFIED_SESSION"))?;
        if live.principal != actor.principal || live.generation != actor.generation {
            return Err(Fault::code("STALE_CLAIM"));
        }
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
    ).bind(p).bind(attempt).fetch_optional(db).await?
        .ok_or_else(|| Fault::code("NOT_FOUND"))
}

pub struct Claim<'a> {
    pub task: &'a str,
    pub current_attempt: Option<&'a str>,
    pub actor: &'a Actor,
}

impl Attempt {
    pub fn same_store(&self) -> bool {
        self.same_store
    }

    pub fn bound_to(&self, binding: &Binding) -> bool {
        self.principal.as_deref() == Some(&binding.principal)
            && self.generation == Some(binding.generation)
            && self.details["installation"] == binding.installation
            && self.details["execution_domain"] == binding.domain
            && self.details["workspace_id"] == binding.workspace
            && self.details["workspace_revision"] == binding.workspace_revision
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

pub async fn authenticate(
    db: &mut PgConnection,
    project: &str,
    claim: &Claim<'_>,
    args: &Value,
    phase: &str,
) -> Result<Attempt> {
    let attempt = load(db, project, id(&args["attempt_id"])?).await?;
    attempt.live_top(claim, phase)?;
    let owned = match authorized(db, project, claim.actor).await? {
        Some(live) => {
            attempt.session.as_deref() == Some(&claim.actor.issuer) && attempt.bound_to(&live)
        }
        None => {
            attempt.session.is_none()
                && attempt.principal.as_deref() == Some(&claim.actor.principal)
        }
    };
    let verified = match (args["claim_token"].as_str(), attempt.verifier.as_ref()) {
        (Some(raw), Some(verifier)) if raw.len() == 64 => {
            let key = hmac::Key::new(hmac::HMAC_SHA256, raw.as_bytes());
            hmac::verify(&key, b"checklist.work.claim.v1", verifier).is_ok()
        }
        _ => false,
    };
    if !owned || !verified {
        if claim.actor.proof.is_none()
            && attempt.session.as_deref() == Some(&claim.actor.issuer)
            && attempt.principal.as_deref() == Some(&claim.actor.principal)
        {
            return Err(Fault::claim_recovery_required(&attempt.id));
        }
        return Err(Fault::code("STALE_CLAIM"));
    }
    if !attempt.details["pending_policy_revision"].is_null() {
        return Err(Fault::policy_ack_required(&attempt.details));
    }
    Ok(attempt)
}

pub async fn finish(
    db: &mut PgConnection,
    project: &str,
    a: &Attempt,
    state: &str,
    details: &Value,
) -> Result<()> {
    let (writes, running): (bool, bool) = sqlx::query_as(
        "WITH RECURSIVE descendants AS (
           SELECT id FROM checklist.attempts WHERE project_id=$1 AND parent_attempt_id=$2 AND state='active'
           UNION SELECT child.id FROM checklist.attempts child JOIN descendants ON child.parent_attempt_id=descendants.id
             WHERE child.project_id=$1 AND child.state='active'
         )
         SELECT EXISTS(SELECT 1 FROM descendants d JOIN checklist.reservations r ON r.project_id=$1 AND r.attempt_id=d.id
                  WHERE r.released_at IS NULL AND r.permission='write'),
                EXISTS(SELECT 1 FROM checklist.workflow_records w WHERE w.project_id=$1 AND w.family='source_execution'
                   AND (w.parent_id=$2 OR w.parent_id IN (SELECT id FROM descendants))
                   AND (w.state IN ('queued','running','interrupted') OR w.details->'process_stop_unverified'='true'::jsonb))",
    ).bind(project).bind(&a.id).fetch_one(&mut *db).await?;
    if writes {
        return Err(Fault::code("CHILD_WRITERS_ACTIVE"));
    }
    if running {
        return Err(Fault::code("SOURCE_EXECUTION_ACTIVE"));
    }
    let ended: bool = sqlx::query_scalar(
        "WITH RECURSIVE descendants AS (
            SELECT id FROM checklist.attempts WHERE project_id=$1 AND parent_attempt_id=$2 AND state='active'
            UNION SELECT child.id FROM checklist.attempts child JOIN descendants ON child.parent_attempt_id=descendants.id
              WHERE child.project_id=$1 AND child.state='active'
          ), ended AS (
            UPDATE checklist.attempts SET state=CASE WHEN id=$2 THEN $4 ELSE 'parent_ended' END,
             revision=revision+1,ended_at=statement_timestamp(),token_verifier=NULL,token_epoch=token_epoch+1,
             details=CASE WHEN id=$2 THEN (details-'review_draft') || $5::jsonb ELSE details END
            WHERE project_id=$1 AND state='active' AND ((id=$2 AND revision=$3) OR id IN (SELECT id FROM descendants))
            RETURNING id,ended_at
          ), releases AS (
            UPDATE checklist.reservations r SET released_at=e.ended_at FROM ended e
             WHERE r.project_id=$1 AND r.attempt_id=e.id AND r.released_at IS NULL
          ) SELECT EXISTS(SELECT 1 FROM ended WHERE id=$2)",
    ).bind(project).bind(&a.id).bind(a.revision).bind(state).bind(details).fetch_one(db).await?;
    if !ended {
        return Err(Error::Conflict.into());
    }
    Ok(())
}

pub fn final_report(args: &Value, actor: &Actor) -> Result<Value> {
    let mut snapshot = json!({});
    if let Some(value) = args.get("final_report") {
        if actor.proof.is_some() {
            return Err(Fault::code("HUMAN_CHANNEL_REQUIRED"));
        }
        let report = crate::validation::text(value, 64_000).map_err(Fault::code)?;
        snapshot = json!({"final_report":report,"final_report_author":actor.principal,
            "final_report_origin":"agent",
            "final_report_sha256":checklist_domain::identity::Digest::hash(report.as_bytes())});
    }
    Ok(snapshot)
}

pub async fn independent(
    db: &mut PgConnection,
    p: &str,
    manifest: &str,
    actor: &Actor,
) -> Result<()> {
    let session = Some(actor.issuer.as_str());
    if contributor(db, p, Some(manifest), &actor.principal, session, &json!([])).await? {
        return Err(Fault::code("REVIEW_INDEPENDENCE"));
    }
    Ok(())
}

/// True when the reviewer shares a principal, a session or a native conversation
/// with a recorded implementation identity of `manifest` or of `recorded`.
/// The shared installation label of one issuer app is not an identity.
pub async fn contributor(
    db: &mut PgConnection,
    p: &str,
    manifest: Option<&str>,
    principal: &str,
    session: Option<&str>,
    recorded: &Value,
) -> Result<bool> {
    Ok(sqlx::query_scalar(include_str!("independence.sql"))
        .bind(p)
        .bind(manifest)
        .bind(principal)
        .bind(session)
        .bind(recorded)
        .fetch_one(db)
        .await?)
}
