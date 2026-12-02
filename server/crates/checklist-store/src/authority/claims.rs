use super::{
    Binding, FrozenClaim, Result, Work, arg_revision,
    attempts::{self, Attempt},
    required_text, reservations, scope_input,
};
use crate::{
    Error,
    projects::{Fault, effective_policy, id, new_id},
    tickets,
};
use checklist_domain::{
    authority::{Access, Scopes, VerifiedFiles},
    triages::WorkEvent,
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn eligible(work: &Work<'_>, binding: &Binding, phase: &str) -> Result<()> {
    let (role, enrollment_role) = if phase == "review" {
        ("reviewer", "reviewer")
    } else {
        ("implementer", "worker")
    };
    let kind = work.ticket["kind"].as_str().unwrap_or("work");
    let policy = effective_policy(&work.settings["policy"], kind);
    if binding
        .roles
        .as_array()
        .is_none_or(|roles| !roles.iter().any(|value| value == enrollment_role))
        || policy["allowed_providers"]
            .as_array()
            .is_none_or(|allowed| !allowed.iter().any(|value| value == &binding.provider))
        || policy["roles"][role]["providers"]
            .as_array()
            .is_none_or(|allowed| !allowed.iter().any(|value| value == &binding.provider))
    {
        return Err(Fault::code("POLICY_DENIED"));
    }
    Ok(())
}

pub(super) fn validate_selection(work: &Work<'_>, args: &Value, phase: &str) -> Result<()> {
    if let Some(binding) = work.binding.as_ref() {
        let assignment = &work.ticket["planned_assignee"];
        if phase == "implementation"
            && (assignment == "human" || assignment["kind"] == "human" || work.assigned_owner)
        {
            return Err(Fault::code("POLICY_DENIED"));
        }
        eligible(work, binding, phase)?;
    }
    if args
        .get("policy_revision")
        .is_some_and(|rev| rev != &work.settings["policy_revision"])
    {
        return Err(Fault::code("POLICY_CHANGED"));
    }
    Ok(())
}

pub(super) async fn require_ready(db: &mut PgConnection, work: &Work<'_>) -> Result<()> {
    if work.ticket["trashed"] == true
        || work.ticket["archived"] == true
        || work.ticket["readiness"] != "ready"
    {
        return Err(Fault::code("NOT_READY"));
    }
    let blocked: Vec<_> = tickets::prerequisites(db, work.project, work.task)
        .await?
        .into_iter()
        .filter(|row| row["required"] == true && row["satisfied"] != true)
        .collect();
    if !blocked.is_empty() {
        return Err(Fault::Rule(
            "DEPENDENCY_UNSATISFIED",
            json!({"prerequisites":blocked}),
        ));
    }
    if work.ticket["disposition"] == "superseded" {
        return Err(Fault::code("TASK_SUPERSEDED"));
    }
    Ok(())
}

pub(super) async fn review_target(
    db: &mut PgConnection,
    work: &Work<'_>,
    a: &Attempt,
    state: &str,
) -> Result<()> {
    if a.phase != "review" {
        return Ok(());
    }
    if a.manifest.is_none()
        || work.ticket["current_manifest_id"].as_str() != a.manifest.as_deref()
        || a.request.is_none()
        || a.gate.is_none()
    {
        return Err(Fault::code("REVIEW_TARGET_MISMATCH"));
    }
    let right: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.review_requests q JOIN checklist.manifests m
         ON m.project_id=q.project_id AND m.task_id=q.task_id AND m.id=q.manifest_id
         WHERE q.project_id=$1 AND q.task_id=$2 AND q.id=$3 AND q.manifest_id=$4 AND q.gate=$5
         AND q.state=$6 AND m.acceptance_revision=$7)",
    )
    .bind(work.project)
    .bind(work.task)
    .bind(&a.request)
    .bind(&a.manifest)
    .bind(&a.gate)
    .bind(state)
    .bind(work.ticket["acceptance_revision"].as_i64().unwrap_or(1))
    .fetch_one(&mut *db)
    .await?;
    if !right {
        return Err(Fault::code("REVIEW_TARGET_MISMATCH"));
    }
    if a.gate.as_deref() == Some("human_approval") {
        return Err(Fault::code("HUMAN_CHANNEL_REQUIRED"));
    }
    let installation = work.binding.as_ref().map(|b| b.installation.as_str());
    let session = work.binding.as_ref().map(|b| b.session.as_str());
    let conflict: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.manifest_contributors c
         WHERE c.project_id=$1 AND c.manifest_id=$2
           AND (c.principal=$3 OR c.session_id=$4 OR c.snapshot->>'installation'=$5))
         OR EXISTS(SELECT 1 FROM checklist.manifests m LEFT JOIN checklist.attempts a
           ON a.project_id=m.project_id AND a.id=m.attempt_id
         WHERE m.project_id=$1 AND m.id=$2
           AND (a.principal=$3 OR a.session_id=$4 OR a.details->>'installation'=$5
             OR m.details->>'author_principal'=$3 OR m.details->>'author_session_id'=$4
             OR m.details->>'author_installation'=$5))",
    )
    .bind(work.project)
    .bind(&a.manifest)
    .bind(&work.actor.principal)
    .bind(session)
    .bind(installation)
    .fetch_one(db)
    .await?;
    if conflict {
        return Err(Fault::code("REVIEW_INDEPENDENCE"));
    }
    Ok(())
}

pub(super) async fn claim(
    db: &mut PgConnection,
    work: &mut Work<'_>,
    args: &Value,
    proof: Option<&VerifiedFiles>,
    frozen: Option<&FrozenClaim<'_>>,
) -> Result<Value> {
    arg_revision(args, &work.ticket)?;
    require_ready(db, work).await?;
    let phase = match args.get("phase") {
        None => "implementation",
        Some(value) => value
            .as_str()
            .filter(|phase| matches!(*phase, "implementation" | "review"))
            .ok_or_else(|| Fault::code("INVALID_INPUT"))?,
    };
    validate_selection(work, args, phase)?;
    if let Some(current) = work.ticket["active_attempt_id"].as_str() {
        let live = attempts::load(db, work.project, current).await?;
        if phase == "implementation"
            && live.phase == phase
            && live.parent.is_none()
            && live.state == "active"
            && live.same_store(work.generation)
            && !live.details["returned_from_review_id"].is_null()
            && work
                .binding
                .as_ref()
                .is_some_and(|binding| live.bound_to(binding))
            && args.get("file_scopes").is_none()
            && args.get("lane_scopes").is_none()
            && frozen.is_none()
        {
            live.policy_current()?;
            let token = attempts::rotate(db, work.project, &live).await?;
            let scopes = attempts::scopes(db, work.project, &live.id, false).await?;
            work.reconcile(db, WorkEvent::Claim { review: false })
                .await?;
            return Ok(claim_view(work, &live, &scopes, token));
        }
        return Err(Fault::code("CLAIM_CONFLICT"));
    }
    if !work.ticket["active_verification_request_id"].is_null() {
        return Err(Fault::code("CLAIM_CONFLICT"));
    }
    if phase == "implementation"
        && !matches!(
            work.ticket["status_category"].as_str(),
            Some("queued" | "blocked")
        )
    {
        return Err(Fault::code("INVALID_TRANSITION"));
    }
    let mut attempt = attempts::fresh(
        work,
        phase,
        None,
        json!({"policy_snapshot":work.settings["policy"]}),
    );
    if phase == "review" {
        attempt.request = Some(id(&args["review_request_id"])?.into());
        attempt.manifest = Some(id(&args["target_manifest_id"])?.into());
        attempt.gate = Some(required_text(args, "gate", 100)?.into());
        review_target(db, work, &attempt, "queued").await?;
        let (revision, snapshot): (Option<i64>, Option<Value>) = sqlx::query_as(
            "SELECT m.policy_revision::bigint,COALESCE(m.details->'policy_snapshot',a.details->'policy_snapshot')
             FROM checklist.manifests m LEFT JOIN checklist.attempts a ON a.project_id=m.project_id AND a.id=m.attempt_id
             WHERE m.project_id=$1 AND m.id=$2",
        ).bind(work.project).bind(&attempt.manifest).fetch_one(&mut *db).await?;
        attempt.policy_revision = revision.or(attempt.policy_revision);
        if let Some(snapshot) = snapshot {
            attempt.details["policy_snapshot"] = snapshot;
        }
    }
    let scopes = scope_input(args, proof, Scopes::default())?;
    if let Some(frozen) = frozen {
        reservations::pin_frozen(db, work.project, &mut attempt, &scopes, frozen).await?;
    }
    reservations::validate(db, work, &attempt, &scopes, &BTreeSet::new()).await?;
    if let Some(request) = attempt.request.as_deref() {
        change_request(db, work.project, request, "queued", "active").await?;
    }
    let token = attempts::insert(db, work.project, &attempt).await?;
    reservations::replace(db, work, &attempt, &scopes).await?;
    let status = if phase == "review" {
        "review"
    } else {
        "active"
    };
    let rev = work
        .point_ticket(db, None, Some(&attempt.id), Some(status))
        .await?;
    work.reconcile(
        db,
        WorkEvent::Claim {
            review: phase == "review",
        },
    )
    .await?;
    work.event(
        "work_claimed",
        rev,
        json!({"attempt_id":attempt.id,"phase":phase}),
    );
    Ok(claim_view(work, &attempt, &scopes, token))
}

pub(super) fn claim_view(work: &Work<'_>, a: &Attempt, scopes: &Scopes, token: String) -> Value {
    let mut reply = a.view(work.project, scopes);
    reply["claim_token"] = json!(token);
    reply["task"] = work.ticket.clone();
    reply
}

async fn change_request(
    db: &mut PgConnection,
    project: &str,
    request: &str,
    from: &str,
    to: &str,
) -> Result<()> {
    let updated = sqlx::query(
        "UPDATE checklist.review_requests SET state=$3,revision=revision+1 WHERE project_id=$1 AND id=$2 AND state=$4",
    ).bind(project).bind(request).bind(to).bind(from).execute(db).await?.rows_affected();
    if updated != 1 {
        return Err(Fault::code("REVIEW_TARGET_MISMATCH"));
    }
    Ok(())
}

pub(super) async fn end(
    db: &mut PgConnection,
    work: &mut Work<'_>,
    method: &str,
    args: &Value,
    proof: Option<&VerifiedFiles>,
) -> Result<Value> {
    let recover = method == "work_recover";
    let attempt = if recover {
        arg_revision(args, &work.ticket)?;
        if work.binding.is_some() && work.settings["policy"]["agent_rule_changes"] != "allowed" {
            return Err(Fault::code("POLICY_DENIED"));
        }
        let Some(attempt_id) = args.get("attempt_id").or_else(|| {
            work.ticket
                .get("active_attempt_id")
                .filter(|v| !v.is_null())
        }) else {
            return Ok(work.ticket.clone());
        };
        let attempt = attempts::load(db, work.project, id(attempt_id)?).await?;
        if attempt.task != work.task {
            return Err(Fault::code("NOT_FOUND"));
        }
        if attempt.state != "active" {
            return Err(Fault::code("STALE_CLAIM"));
        }
        if !attempt.same_store(work.generation) {
            let proof = proof.ok_or_else(|| Fault::code("FILE_ACCESS_REQUIRED"))?;
            let prior = attempts::scopes(db, work.project, &attempt.id, false).await?;
            if !prior.files.is_empty()
                && (proof.files().len() != prior.files.len()
                    || prior.files.iter().any(|old| {
                        !proof.files().iter().any(|file| {
                            file.storage_id == old.storage_id
                                && file.canonical_path == old.canonical_path
                                && file.access == old.access
                        })
                    }))
            {
                return Err(Fault::code("ROOT_MISMATCH"));
            }
        }
        attempt
    } else {
        attempts::authenticate(db, work, args).await?
    };
    attempts::require_no_writable_children(db, work.project, &attempt).await?;
    let reason = required_text(args, "reason", 4000)?;
    let details = if recover {
        if args["action"] != "confirm_stopped_revoke" {
            return Err(Fault::code("RECOVERY_REQUIRED"));
        }
        let observations = evidence_refs(args, "observation_refs")?;
        let file_state = evidence_refs(args, "file_state_refs")?;
        let details = json!({"recovery_reason":reason,"recovery_origin":work.actor.origin(),
            "recovered_by":work.actor.principal,"recovery_session_id":work.binding.as_ref().map(|b| b.session.as_str()),
            "stop_observation_refs":observations,"file_state_refs":file_state});
        stop_runs(db, work, &attempt, args, &details).await?;
        details
    } else {
        attempts::require_no_source(db, work.project, &attempt).await?;
        let mut details = json!({"reason":reason});
        if args.get("final_report").is_some() {
            work.worker()?;
            let report = required_text(args, "final_report", 32000)?;
            details["final_report"] = json!(report);
            details["final_report_author"] = json!(work.actor.principal);
            details["final_report_origin"] = json!("agent");
            details["final_report_sha256"] =
                json!(checklist_domain::identity::Digest::hash(report.as_bytes()));
        }
        details
    };
    let state = if recover { "revoked" } else { "released" };
    let category = if recover {
        "blocked"
    } else if attempt.phase == "review" {
        "review"
    } else {
        "queued"
    };
    finish_for_pickup(db, work, &attempt, state, category, &details).await?;
    let revision = work.ticket["revision"].as_i64().ok_or(Error::Conflict)?;
    work.event(
        if recover {
            "claim_revoked"
        } else {
            "work_released"
        },
        revision,
        json!({"attempt_id":attempt.id,"reason":reason}),
    );
    if attempt.parent.is_some() {
        return Ok(json!({"attempt_id":attempt.id,"state":state}));
    }
    Ok(work.ticket.clone())
}

pub(super) async fn finish_for_pickup(
    db: &mut PgConnection,
    work: &mut Work<'_>,
    a: &Attempt,
    state: &str,
    category: &str,
    details: &Value,
) -> Result<()> {
    if let Some(request) = a.request.as_deref() {
        let target = if work.ticket["current_manifest_id"].as_str() == a.manifest.as_deref() {
            "queued"
        } else {
            "superseded"
        };
        change_request(db, work.project, request, "active", target).await?;
    }
    attempts::finish(db, work.project, a, state, details).await?;
    if a.parent.is_none() {
        work.point_ticket(db, Some(&a.id), None, Some(category))
            .await?;
        work.reconcile(db, WorkEvent::Status).await?;
    }
    Ok(())
}

fn evidence_refs<'a>(args: &'a Value, key: &str) -> Result<Vec<&'a str>> {
    let refs = args[key]
        .as_array()
        .filter(|refs| !refs.is_empty() && refs.len() <= 200)
        .ok_or_else(|| Fault::code("RECOVERY_REQUIRED"))?;
    refs.iter()
        .map(|value| Ok(crate::projects::string(value, 1024, false)?.trim()))
        .collect()
}

async fn stop_runs(
    db: &mut PgConnection,
    work: &Work<'_>,
    a: &Attempt,
    args: &Value,
    details: &Value,
) -> Result<()> {
    let runs = attempts::source_runs(db, work.project, &a.id).await?;
    if runs.is_empty() {
        return Ok(());
    }
    let names = evidence_refs(args, "source_execution_ids")?;
    if names.len() != runs.len() || !runs.iter().all(|(id, _)| names.contains(&id.as_str())) {
        return Err(Fault::code("RECOVERY_REQUIRED"));
    }
    let revisions = args["expected_source_execution_revisions"]
        .as_object()
        .ok_or_else(|| Fault::code("REVISION_CONFLICT"))?;
    if revisions.len() != runs.len()
        || runs
            .iter()
            .any(|(id, rev)| revisions.get(id).and_then(Value::as_i64) != Some(*rev))
    {
        return Err(Fault::code("REVISION_CONFLICT"));
    }
    let mut details = details.clone();
    details["process_stop_unverified"] = false.into();
    details["stop_verified_by"] = json!(work.actor.principal);
    for (id, revision) in runs {
        sqlx::query(
            "UPDATE checklist.workflow_records SET state='stopped',revision=revision+1,
             details=details || $4::jsonb || jsonb_build_object('finished_at',statement_timestamp())
             WHERE project_id=$1 AND id=$2 AND revision=$3",
        )
        .bind(work.project)
        .bind(id)
        .bind(revision)
        .bind(&details)
        .execute(&mut *db)
        .await?;
    }
    Ok(())
}

pub(super) async fn checkpoint(
    db: &mut PgConnection,
    work: &mut Work<'_>,
    method: &str,
    args: &Value,
    proof: Option<&VerifiedFiles>,
) -> Result<Value> {
    let mut attempt = attempts::authenticate(db, work, args).await?;
    let mut scopes = attempts::scopes(db, work.project, &attempt.id, false).await?;
    if method == "work_scope_adjust"
        || args.get("file_scopes").is_some()
        || args.get("lane_scopes").is_some()
    {
        attempt.policy_current()?;
        if let Some(b) = &work.binding {
            eligible(work, b, &attempt.phase)?;
        }
        let ancestors = attempts::live_ancestors(db, work, &attempt).await?;
        attempts::require_no_source(db, work.project, &attempt).await?;
        scopes = scope_input(args, proof, scopes)?;
        if let Some(parent) = ancestors.first() {
            let bound = attempts::scopes(db, work.project, &parent.id, false).await?;
            if !bound.encloses(&scopes) {
                return Err(Fault::code("SCOPE_CONFLICT"));
            }
        }
        let children = attempts::descendants(db, work.project, &attempt).await?;
        let mut delegated = BTreeMap::<String, i32>::new();
        for child in &children {
            let reserved = attempts::scopes(db, work.project, &child.id, false).await?;
            if reserved
                .files
                .iter()
                .any(|file| file.access == Access::Write && !scopes.encloses_file(file))
            {
                return Err(Fault::code("CHILD_WRITERS_ACTIVE"));
            }
            if child.parent.as_deref() == Some(&attempt.id) {
                for lane in reserved.lanes {
                    *delegated.entry(lane.lane_id).or_default() += lane.units;
                }
            }
        }
        if delegated
            .iter()
            .any(|(lane, units)| scopes.units(lane) < *units)
        {
            return Err(Fault::code("CHILD_WRITERS_ACTIVE"));
        }
        let exempt = children
            .into_iter()
            .chain(ancestors)
            .map(|a| a.id)
            .collect();
        reservations::validate(db, work, &attempt, &scopes, &exempt).await?;
        reservations::replace(db, work, &attempt, &scopes).await?;
    }
    let report = if method == "work_checkpoint" {
        json!({"progress":required_text(args, "progress", 32000)?,
            "waiting_for_resource":args.get("waiting_for_resource").map(|_| required_text(args, "waiting_for_resource", 200)).transpose()?})
    } else {
        json!({})
    };
    let (revision, details): (i64, Value) = sqlx::query_as(
        "UPDATE checklist.attempts SET revision=revision+1,details=(details || $4::jsonb) ||
           CASE WHEN $5 THEN jsonb_build_object('last_checkpoint',statement_timestamp(),
             'waiting_since', CASE
                 WHEN ($4::jsonb)->>'waiting_for_resource' IS NULL THEN NULL
                 WHEN details->>'waiting_for_resource' IS DISTINCT FROM ($4::jsonb)->>'waiting_for_resource'
                    THEN statement_timestamp()
                 ELSE (details->>'waiting_since')::timestamptz END,
             'waiting_seconds', COALESCE((details->>'waiting_seconds')::bigint,0) +
               CASE WHEN details->>'waiting_since' IS NOT NULL AND
                    details->>'waiting_for_resource' IS DISTINCT FROM ($4::jsonb)->>'waiting_for_resource'
                 THEN GREATEST(0,EXTRACT(EPOCH FROM statement_timestamp()-(details->>'waiting_since')::timestamptz)::bigint)
                 ELSE 0 END)
           ELSE '{}'::jsonb END,
           health_progress_at=CASE WHEN $5 AND details->'progress' IS DISTINCT FROM ($4::jsonb)->'progress'
              THEN statement_timestamp() ELSE health_progress_at END
         WHERE project_id=$1 AND id=$2 AND revision=$3 RETURNING revision::bigint,details::jsonb",
    ).bind(work.project).bind(&attempt.id).bind(attempt.revision).bind(&report)
      .bind(method == "work_checkpoint").fetch_one(&mut *db).await?;
    attempt.revision = revision;
    attempt.details = details;
    let mut value = attempt.view(work.project, &scopes);
    if method == "work_checkpoint" {
        let checkpoint = new_id();
        sqlx::query(
            "INSERT INTO checklist.workflow_records(project_id,id,task_id,family,revision,parent_id,actor,created_at,details)
             VALUES ($1,$2,$3,'checkpoint',1,$4,$5,statement_timestamp(),$6)",
        ).bind(work.project).bind(&checkpoint).bind(work.task).bind(&attempt.id).bind(&work.actor.principal)
          .bind(json!({"progress":report["progress"],"session_id":attempt.session,
              "direction_ids":args["direction_ids"],"waiting_for_resource":report["waiting_for_resource"]})).execute(&mut *db).await?;
        value["checkpoint_id"] = json!(checkpoint);
    }
    work.event(
        if method == "work_checkpoint" {
            method
        } else {
            "work_scopes_adjusted"
        },
        revision,
        json!({"attempt_id":attempt.id}),
    );
    Ok(value)
}
