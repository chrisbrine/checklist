//! Scoped claim verification and restoration of the submitted holder.

use super::{Result, Review, policy_for};
use checklist_store_core::Error;
use checklist_store_projects::new_id;
use checklist_store_tickets as tickets;
use serde_json::{Value, json};
use sqlx::PgConnection;

use checklist_store_review::claim::{self, Binding};
pub(super) use checklist_store_review::claim::{
    Attempt, allowed, authorized, binding, contributor, final_report, independent, load,
};

pub(super) async fn validate_actor(db: &mut PgConnection, work: &Review<'_>) -> Result<()> {
    claim::validate_actor(
        db,
        (work.project, work.task),
        &work.ticket,
        &work.actor,
        work.write,
    )
    .await
}

impl Review<'_> {
    pub(super) fn claim(&self) -> claim::Claim<'_> {
        claim::Claim {
            task: self.task,
            ticket: &self.ticket,
            current_attempt: super::attempt_id(&self.ticket),
            actor: &self.actor,
        }
    }
}

pub(super) async fn authenticate(
    db: &mut PgConnection,
    work: &Review<'_>,
    args: &Value,
    phase: &str,
) -> Result<Attempt> {
    claim::authenticate(db, work.project, &work.claim(), args, phase).await
}

pub(super) async fn finish(
    db: &mut PgConnection,
    work: &Review<'_>,
    attempt: &Attempt,
    state: &str,
    details: &Value,
) -> Result<()> {
    claim::finish(db, work.project, attempt, state, details).await
}

pub(super) async fn restore(
    db: &mut PgConnection,
    work: &Review<'_>,
    prior: Option<&Attempt>,
    review: &str,
) -> Result<Value> {
    let Some(Implementer {
        previous,
        session,
        binding,
    }) = implementer(db, work, prior).await?
    else {
        return Ok(fallback("IMPLEMENTER_UNAVAILABLE"));
    };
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
    copy_reservations(db, work, previous, &id).await?;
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
    work: &mut Review<'_>,
    review: &str,
    body: &str,
    returned: Option<&mut Value>,
) -> Result<Option<String>> {
    let notice = checklist_store_communication::messages::ProtectedMessage {
        project: work.project,
        task: work.task,
        body,
        kind: checklist_domain::communication::ProtectedNotice::Verdict,
    };
    let details = json!({"review_id":review,"implementation_return":returned.is_some()});
    let Some(recorded) = checklist_store_communication::messages::append_verdict(
        db,
        notice,
        &work.actor,
        details,
        returned.is_some(),
    )
    .await?
    else {
        return Ok(None);
    };
    let message = recorded.outcome["id"]
        .as_str()
        .ok_or(Error::Conflict)?
        .to_owned();
    if let Some(result) = returned {
        result["deliveries"] = recorded.outcome["deliveries"].clone();
        result["message_id"] = json!(message);
        result
            .as_object_mut()
            .ok_or(Error::Conflict)?
            .remove("generation");
    }
    work.events.extend(recorded.events);
    Ok(Some(message))
}

struct Implementer<'a> {
    previous: &'a Attempt,
    session: &'a str,
    binding: Binding,
}
async fn implementer<'a>(
    db: &mut PgConnection,
    work: &Review<'_>,
    prior: Option<&'a Attempt>,
) -> Result<Option<Implementer<'a>>> {
    let Some(previous) = prior else {
        return Ok(None);
    };
    let Some(session) = previous.session.as_deref() else {
        return Ok(None);
    };
    let Some(binding) = binding(db, work.project, session).await? else {
        return Ok(None);
    };
    if previous.task != work.task
        || previous.state != "submitted"
        || previous.phase != "implementation"
        || !previous.same_store()
        || !previous.bound_to(&binding)
    {
        return Ok(None);
    }

    Ok(Some(Implementer {
        previous,
        session,
        binding,
    }))
}
async fn copy_reservations(
    db: &mut PgConnection,
    work: &Review<'_>,
    previous: &Attempt,
    id: &str,
) -> Result<()> {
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
    ).bind(work.project).bind(&previous.id).bind(id).execute(db).await?;

    Ok(())
}
