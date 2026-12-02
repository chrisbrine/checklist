//! Scoped claim verification and restoration of the submitted holder.

use super::{Result, Review, attempt_id, input, policy_for};
use crate::{
    Error,
    projects::{Actor, Fault, id, new_id},
    tickets,
};
use ring::hmac;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeMap;
use uuid::Uuid;

#[derive(sqlx::FromRow)]
pub(super) struct Attempt {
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
pub(super) struct Binding {
    pub principal: String,
    pub generation: i64,
    pub provider: String,
    pub installation: String,
    pub domain: String,
    pub workspace: String,
    pub workspace_revision: i64,
    pub roles: Value,
}

pub(super) async fn binding(
    db: &mut PgConnection,
    p: &str,
    session: &str,
) -> Result<Option<Binding>> {
    lookup(db, p, session, true).await
}

async fn lookup(
    db: &mut PgConnection,
    p: &str,
    session: &str,
    lock: bool,
) -> Result<Option<Binding>> {
    let mut query = String::from(
        "SELECT s.principal::text,s.authorization_generation::bigint AS generation,s.provider,
            s.native_installation::text AS installation,w.binding_scope::text AS domain,w.id::text AS workspace,
            w.revision::bigint AS workspace_revision,b.attestation->'roles' AS roles
         FROM checklist.sessions s
         JOIN checklist.issuer_bindings i ON i.id=s.id
         JOIN checklist.session_projects sp ON sp.session_id=s.id AND sp.project_id=$1
         JOIN checklist.project_grants g ON g.issuer_id=s.id AND g.project_id=sp.project_id
         JOIN checklist.identity_broker_sessions b ON b.session_id=s.id
         JOIN checklist.workspace_grants w ON w.id=sp.workspace_id AND w.id=g.workspace_id
            AND w.id=b.workspace_id AND w.project_id=sp.project_id
         JOIN checklist.issuer_bindings machine ON machine.id=s.machine_id AND machine.id=w.machine_id
         JOIN checklist.project_grants mg ON mg.project_id=w.project_id AND mg.issuer_id=machine.id
         WHERE s.id=$2 AND s.state IN ('active','connected') AND s.ended_at IS NULL
            AND s.native_installation IS NOT NULL AND s.native_conversation_id IS NOT NULL
            AND i.kind='agent_session' AND i.principal=s.principal AND i.generation=s.authorization_generation
            AND sp.generation=s.authorization_generation AND sp.status='active'
            AND machine.generation=b.machine_generation AND w.revision=b.workspace_revision
            AND mg.generation=b.machine_grant_generation
            AND i.revoked_at IS NULL AND machine.revoked_at IS NULL AND g.revoked_at IS NULL
            AND mg.revoked_at IS NULL AND w.revoked_at IS NULL AND w.permission='write'",
    );
    if lock {
        query.push_str(" FOR SHARE OF s,i,sp,g,w,b,machine,mg");
    }
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(query))
        .bind(p)
        .bind(session)
        .fetch_optional(db)
        .await?)
}

pub(super) async fn authorized(
    db: &mut PgConnection,
    p: &str,
    actor: &Actor,
) -> Result<Option<Binding>> {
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

pub(super) async fn validate_actor(db: &mut PgConnection, work: &Review<'_>) -> Result<()> {
    if work.write {
        authorized(db, work.project, &work.actor).await?;
    } else if work.actor.proof.is_none() {
        let live = lookup(db, work.project, &work.actor.issuer, false)
            .await?
            .ok_or_else(|| Fault::code("UNVERIFIED_SESSION"))?;
        if live.principal != work.actor.principal || live.generation != work.actor.generation {
            return Err(Fault::code("STALE_CLAIM"));
        }
    }
    Ok(())
}

pub(super) fn allowed(policy: &Value, binding: &Binding, review: bool) -> bool {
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

pub(super) async fn load(db: &mut PgConnection, p: &str, attempt: &str) -> Result<Attempt> {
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

impl Attempt {
    pub(super) fn bound_to(&self, binding: &Binding) -> bool {
        self.principal.as_deref() == Some(&binding.principal)
            && self.generation == Some(binding.generation)
            && self.details["installation"] == binding.installation
            && self.details["execution_domain"] == binding.domain
            && self.details["workspace_id"] == binding.workspace
            && self.details["workspace_revision"] == binding.workspace_revision
    }

    pub(super) fn live_top(&self, work: &Review<'_>, phase: &str) -> Result<()> {
        if self.task != work.task
            || self.parent.is_some()
            || self.state != "active"
            || self.phase != phase
            || !self.same_store
            || attempt_id(&work.ticket) != Some(&self.id)
        {
            return Err(Fault::code("STALE_CLAIM"));
        }
        if self.details["policy_authority_revoked"] == true {
            return Err(Fault::code("POLICY_DENIED"));
        }
        if !self.details["pending_policy_revision"].is_null() {
            return Err(Fault::code("POLICY_ACK_REQUIRED"));
        }
        Ok(())
    }
}

pub(super) async fn authenticate(
    db: &mut PgConnection,
    work: &Review<'_>,
    args: &Value,
    phase: &str,
) -> Result<Attempt> {
    let attempt = load(db, work.project, id(&args["attempt_id"])?).await?;
    attempt.live_top(work, phase)?;
    let owned = match authorized(db, work.project, &work.actor).await? {
        Some(live) => {
            attempt.session.as_deref() == Some(&work.actor.issuer) && attempt.bound_to(&live)
        }
        None => {
            attempt.session.is_none() && attempt.principal.as_deref() == Some(&work.actor.principal)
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
        return Err(Fault::code("STALE_CLAIM"));
    }
    Ok(attempt)
}

pub(super) async fn finish(
    db: &mut PgConnection,
    work: &Review<'_>,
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
    ).bind(work.project).bind(&a.id).fetch_one(&mut *db).await?;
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
    ).bind(work.project).bind(&a.id).bind(a.revision).bind(state).bind(details).fetch_one(db).await?;
    if !ended {
        return Err(Error::Conflict.into());
    }
    Ok(())
}

pub(super) fn final_report(args: &Value, actor: &Actor) -> Result<Value> {
    let mut snapshot = json!({});
    if let Some(value) = args.get("final_report") {
        if actor.proof.is_some() {
            return Err(Fault::code("HUMAN_CHANNEL_REQUIRED"));
        }
        let report = input(super::validation::text(value, 64_000))?;
        snapshot = json!({"final_report":report,"final_report_author":actor.principal,
            "final_report_origin":"agent",
            "final_report_sha256":checklist_domain::identity::Digest::hash(report.as_bytes())});
    }
    Ok(snapshot)
}

pub(super) async fn independent(
    db: &mut PgConnection,
    p: &str,
    manifest: &str,
    actor: &Actor,
    installation: &str,
) -> Result<()> {
    if contributor(
        db,
        p,
        manifest,
        &actor.principal,
        Some(&actor.issuer),
        Some(installation),
    )
    .await?
    {
        return Err(Fault::code("REVIEW_INDEPENDENCE"));
    }
    Ok(())
}

pub(super) async fn contributor(
    db: &mut PgConnection,
    p: &str,
    manifest: &str,
    principal: &str,
    session: Option<&str>,
    installation: Option<&str>,
) -> Result<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.manifest_contributors c
         WHERE c.project_id=$1 AND c.manifest_id=$2
           AND (c.principal=$3 OR c.session_id=$4 OR c.snapshot->>'installation'=$5))
         OR EXISTS(SELECT 1 FROM checklist.manifests m LEFT JOIN checklist.attempts a
           ON a.project_id=m.project_id AND a.task_id=m.task_id AND a.id=m.attempt_id
         WHERE m.project_id=$1 AND m.id=$2
           AND (a.principal=$3 OR a.session_id=$4 OR a.details->>'installation'=$5
             OR m.details->>'author_principal'=$3 OR m.details->>'author_session_id'=$4
             OR m.details->>'author_installation'=$5))",
    )
    .bind(p)
    .bind(manifest)
    .bind(principal)
    .bind(session)
    .bind(installation)
    .fetch_one(db)
    .await?)
}

pub(super) async fn restore(
    db: &mut PgConnection,
    work: &Review<'_>,
    prior: Option<&Attempt>,
    review: &str,
) -> Result<Value> {
    let Some(previous) = prior else {
        return Ok(fallback("IMPLEMENTER_UNAVAILABLE"));
    };
    let Some(session) = previous.session.as_deref() else {
        return Ok(fallback("IMPLEMENTER_UNAVAILABLE"));
    };
    let Some(binding) = binding(db, work.project, session).await? else {
        return Ok(fallback("IMPLEMENTER_UNAVAILABLE"));
    };
    if previous.task != work.task
        || previous.state != "submitted"
        || previous.phase != "implementation"
        || !previous.same_store
        || !previous.bound_to(&binding)
    {
        return Ok(fallback("IMPLEMENTER_UNAVAILABLE"));
    }
    let policy = policy_for(&work.ticket, &work.settings["policy"]);
    let assigned_owner: bool = sqlx::query_scalar(
        "SELECT assigned_owner FROM checklist.tickets WHERE project_id=$1 AND id=$2",
    )
    .bind(work.project)
    .bind(work.task)
    .fetch_one(&mut *db)
    .await?;
    if assigned_owner || !allowed(&policy, &binding, false) {
        return Ok(fallback("POLICY_DENIED"));
    }
    if work.ticket["readiness"] != "ready"
        || work.ticket["trashed"] == true
        || work.ticket["archived"] == true
        || work.ticket["disposition"] == "superseded"
    {
        return Ok(fallback("NOT_READY"));
    }
    if tickets::prerequisites(db, work.project, work.task)
        .await?
        .iter()
        .any(|r| r["required"] == true && r["satisfied"] != true)
    {
        return Ok(fallback("DEPENDENCY_UNSATISFIED"));
    }
    if let Some(code) = reservation_conflict(db, work, previous, &binding).await? {
        return Ok(fallback(code));
    }
    let id = new_id();
    let details = json!({"policy_snapshot":work.settings["policy"],"installation":binding.installation,
        "execution_domain":binding.domain,"workspace_id":binding.workspace,
        "workspace_revision":binding.workspace_revision,"returned_from_review_id":review,
        "review_return_from_attempt_id":previous.id});
    sqlx::query(
        "INSERT INTO checklist.attempts(project_id,id,revision,task_id,session_id,principal,phase,state,
          authorization_generation,policy_revision,started_at,health_progress_at,details,authority_incarnation,authority_epoch)
         SELECT $1,$2,1,$3,$4,$5,'implementation','active',$6,$7,statement_timestamp(),statement_timestamp(),$8,
          i.incarnation,i.authority_epoch FROM checklist.installation i WHERE i.singleton",
    ).bind(work.project).bind(&id).bind(work.task).bind(session).bind(&binding.principal)
      .bind(binding.generation).bind(work.settings["policy_revision"].as_i64()).bind(details).execute(&mut *db).await?;
    sqlx::query(
        "WITH copied AS (
           INSERT INTO checklist.reservations(project_id,attempt_id,ordinal,scope_kind,permission,
             workspace_id,storage_id,canonical_path,declared_path,path_digest,lane_id,units)
           SELECT r.project_id,$3,r.ordinal,r.scope_kind,r.permission,r.workspace_id,r.storage_id,
             r.canonical_path,r.declared_path,r.path_digest,r.lane_id,r.units
            FROM checklist.reservations r JOIN checklist.attempts a ON a.project_id=r.project_id AND a.id=r.attempt_id
            WHERE r.project_id=$1 AND r.attempt_id=$2 AND r.released_at=a.ended_at
           RETURNING project_id,attempt_id,ordinal,storage_id,canonical_path,scope_kind,permission
         ) INSERT INTO checklist.reservation_path_prefixes(storage_id,prefix_digest,project_id,attempt_id,ordinal)
          SELECT r.storage_id,prefix,r.project_id,r.attempt_id,r.ordinal FROM copied r
          CROSS JOIN LATERAL checklist.authority_path_prefixes(r.canonical_path) prefix
          WHERE r.scope_kind='file' AND r.permission='write'",
    ).bind(work.project).bind(&previous.id).bind(&id).execute(db).await?;
    Ok(
        json!({"state":"active","attempt_id":id,"session_id":session,"generation":binding.generation}),
    )
}

async fn reservation_conflict(
    db: &mut PgConnection,
    work: &Review<'_>,
    previous: &Attempt,
    binding: &Binding,
) -> Result<Option<&'static str>> {
    let (changed_binding, overlap): (bool, bool) = sqlx::query_as(
        "WITH old AS (
           SELECT r.* FROM checklist.reservations r JOIN checklist.attempts a ON a.project_id=r.project_id AND a.id=r.attempt_id
             WHERE r.project_id=$1 AND r.attempt_id=$2 AND r.released_at=a.ended_at AND r.scope_kind='file'
         ), candidate AS (
           SELECT o.canonical_path,r.project_id,r.attempt_id,r.canonical_path AS live_path
            FROM old o CROSS JOIN LATERAL checklist.authority_path_prefixes(o.canonical_path) prefix
            JOIN checklist.reservations r ON r.storage_id=o.storage_id AND r.path_digest=prefix
              AND r.scope_kind='file' AND r.permission='write' AND r.released_at IS NULL
            WHERE o.permission='write'
           UNION
           SELECT o.canonical_path,r.project_id,r.attempt_id,r.canonical_path
            FROM old o JOIN checklist.reservation_path_prefixes p
              ON p.storage_id=o.storage_id AND p.prefix_digest=o.path_digest
            JOIN checklist.reservations r ON r.project_id=p.project_id AND r.attempt_id=p.attempt_id AND r.ordinal=p.ordinal
              AND r.released_at IS NULL AND r.scope_kind='file' AND r.permission='write'
            WHERE o.permission='write'
         )
         SELECT EXISTS(SELECT 1 FROM old WHERE workspace_id IS DISTINCT FROM $3),
            EXISTS(SELECT 1 FROM candidate c JOIN checklist.attempts a ON a.project_id=c.project_id AND a.id=c.attempt_id
              WHERE a.state='active' AND (c.canonical_path=c.live_path OR c.canonical_path='/' OR c.live_path='/'
                OR starts_with(c.canonical_path,c.live_path || '/') OR starts_with(c.live_path,c.canonical_path || '/')))",
    ).bind(work.project).bind(&previous.id).bind(&binding.workspace).fetch_one(&mut *db).await?;
    if changed_binding || overlap {
        return Ok(Some(if changed_binding {
            "ROOT_MISMATCH"
        } else {
            "SCOPE_CONFLICT"
        }));
    }
    let lanes: Vec<(String, i64)> = sqlx::query_as(
        "SELECT old.lane_id,old.units+COALESCE(sum(live.units) FILTER(WHERE a.id IS NOT NULL),0)
          FROM checklist.reservations old JOIN checklist.attempts prior
            ON prior.project_id=old.project_id AND prior.id=old.attempt_id AND old.released_at=prior.ended_at
          LEFT JOIN checklist.reservations live ON live.project_id=old.project_id AND live.lane_id=old.lane_id
            AND live.released_at IS NULL AND live.parent_attempt_id IS NULL AND live.scope_kind='lane'
          LEFT JOIN checklist.attempts a ON a.project_id=live.project_id AND a.id=live.attempt_id
            AND a.state='active' AND a.parent_attempt_id IS NULL
          WHERE old.project_id=$1 AND old.attempt_id=$2 AND old.scope_kind='lane'
          GROUP BY old.lane_id,old.units",
    ).bind(work.project).bind(&previous.id).fetch_all(db).await?;
    Ok(lanes
        .iter()
        .any(|(lane, total)| {
            *total
                > work.settings["policy"]["lane_capacities"][lane]
                    .as_i64()
                    .unwrap_or(1)
        })
        .then_some("LANE_FULL"))
}

fn fallback(code: &'static str) -> Value {
    let reason = match code {
        "POLICY_DENIED" => "Current implementation policy does not permit the submitted holder.",
        "NOT_READY" => "The ticket is no longer ready for implementation.",
        "DEPENDENCY_UNSATISFIED" => "A required prerequisite is still open.",
        "ROOT_MISMATCH" => "The submitted workspace no longer matches the current binding.",
        "SCOPE_CONFLICT" => "The former file scope conflicts with a current writer.",
        "LANE_FULL" => "The former lane scope is no longer available.",
        _ => "The submitted holder has no matching current native authority.",
    };
    json!({"state":"queued","code":code,"reason":reason})
}

pub(super) async fn notice(
    db: &mut PgConnection,
    work: &Review<'_>,
    review: &str,
    body: &str,
    returned: Option<&mut Value>,
) -> Result<Option<String>> {
    let mut recipients = BTreeMap::new();
    if let Some(result) = returned.as_deref()
        && let (Some(session), Some(generation)) =
            (result["session_id"].as_str(), result["generation"].as_i64())
        && session != work.actor.issuer
    {
        recipients.insert(
            session.to_owned(),
            (generation, "holder", result["attempt_id"].as_str()),
        );
    }
    if let Some((session, generation)) = sqlx::query_as::<_, (String, i64)>(
        "SELECT o.session_id::text,o.authorization_generation::bigint
           FROM checklist.triage_memberships m JOIN checklist.triage_orchestrations o
             ON o.project_id=m.project_id AND o.triage_id=m.triage_id
          WHERE m.project_id=$1 AND m.task_id=$2 AND m.exited_at IS NULL AND o.ended_at IS NULL AND o.state='active'",
    ).bind(work.project).bind(work.task).fetch_optional(&mut *db).await?
        && session != work.actor.issuer
        && binding(db, work.project, &session).await?.is_some_and(|current| current.generation == generation)
    {
        recipients.entry(session).or_insert((generation, "triage_orchestrator", None));
    }
    if returned.is_none() && recipients.is_empty() {
        return Ok(None);
    }
    let message = new_id();
    crate::base::lock_record_order(db).await?;
    sqlx::query(
        "INSERT INTO checklist.messages(project_id,id,revision,task_id,author,author_session_id,author_kind,
          origin,kind,effective_audience,body,created_at,details,pickup_pending)
         VALUES ($1,$2,1,$3,$4,$5,'worker','agent','note','all',$6,statement_timestamp(),
           jsonb_build_object('review_id',$7::text,'implementation_return',$8::boolean),$9)",
    ).bind(work.project).bind(&message).bind(work.task).bind(&work.actor.principal)
      .bind(&work.actor.issuer).bind(body).bind(review).bind(returned.is_some()).bind(recipients.is_empty())
      .execute(&mut *db).await?;
    let mut deliveries = Vec::with_capacity(recipients.len());
    for (session, (generation, role, attempt)) in recipients {
        let delivery = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO checklist.deliveries(project_id,id,revision,message_id,recipient_session_id,
              recipient_generation,recipient_attempt_id,recipient_role,state,created_at,external_outcome)
             VALUES ($1,$2,1,$3,$4,$5,$6,$7,'queued',statement_timestamp(),'never_dispatched')",
        ).bind(work.project).bind(&delivery).bind(&message).bind(&session)
          .bind(generation).bind(attempt).bind(role).execute(&mut *db).await?;
        deliveries
            .push(json!({"delivery_id":delivery,"recipient_session_id":session,"state":"queued"}));
    }
    if let Some(result) = returned {
        result["deliveries"] = json!(deliveries);
        result["message_id"] = json!(message);
        result
            .as_object_mut()
            .ok_or(Error::Conflict)?
            .remove("generation");
    }
    Ok(Some(message))
}
