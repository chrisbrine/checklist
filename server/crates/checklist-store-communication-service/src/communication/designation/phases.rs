use super::form::{GRANT, designation_grant};
use super::*;

pub(super) async fn load_answer(
    db: &mut PgConnection,
    work: &Write<'_>,
    request: &str,
    response: &str,
    session: &str,
    generation: i64,
) -> Result<Answer, Fault> {
    let answer: Answer = sqlx::query_as(
        "SELECT r.task_id::text AS task,r.requester_session_id::text AS requester,
                r.requester_generation::bigint,r.state,r.form,r.details,r.form_revision::bigint,
                rr.form_revision::bigint AS response_revision,rr.payload,rr.origin,
                p.challenge_id AS proof,
                (SELECT MAX(e.seq) FROM checklist.events e WHERE e.project_id=r.project_id
                 AND e.entity_id=r.task_id AND e.owner_proof_id=p.challenge_id AND e.kind='human_request_answered'
                 AND e.payload @> jsonb_build_object('request_id',r.id,'response_id',rr.id,
                        'form_revision',r.form_revision,'complete',true)) AS event
         FROM checklist.human_requests r JOIN checklist.request_responses rr
            ON rr.project_id=r.project_id AND rr.request_id=r.id
         LEFT JOIN checklist.owner_proofs p ON p.challenge_id=rr.proof_id AND p.project_id=r.project_id
           AND p.action='human_request_answer' AND p.incarnation=(SELECT incarnation FROM checklist.installation)
         WHERE r.project_id=$1 AND r.id=$2 AND rr.id=$3",
    ).bind(work.project).bind(request).bind(response).fetch_optional(&mut *db).await?
      .ok_or_else(|| refusal("response_not_on_request"))?;
    if answer.requester.as_deref() != Some(session) {
        return Err(refusal("request_not_created_by_caller"));
    }
    if answer.requester_generation != Some(generation) {
        return Err(refusal("session_not_registered"));
    }
    if answer.origin != "owner_verified" {
        return Err(refusal("response_not_from_owner"));
    }
    if answer.payload["complete"] != true
        || !matches!(answer.payload["action"].as_str(), Some("answered" | "send"))
    {
        return Err(refusal("answer_not_complete"));
    }
    if answer.response_revision != answer.form_revision
        || answer.payload["form_identity"] != answer.details["form_identity"]
    {
        return Err(refusal("answer_for_old_form"));
    }
    if answer.state != "answered" {
        return Err(refusal("answer_not_complete"));
    }
    Ok(answer)
}

/// The latest complete owner answer, not revoked since; returns its owner proof and event.
pub(super) async fn validate_answer(
    db: &mut PgConnection,
    project: &str,
    request: &str,
    response: &str,
    answer: &Answer,
    head: &Head,
) -> Result<(Uuid, i64), Fault> {
    let latest: Option<String> = sqlx::query_scalar(
        "SELECT id::text FROM checklist.request_responses WHERE project_id=$1 AND request_id=$2
           AND payload @> '{\"complete\":true}' ORDER BY created_at DESC,id DESC LIMIT 1",
    )
    .bind(project)
    .bind(request)
    .fetch_optional(&mut *db)
    .await?;
    if latest.as_deref() != Some(response) {
        return Err(refusal("answer_superseded"));
    }
    let (proof, sequence) = answer
        .proof
        .zip(answer.event)
        .ok_or_else(|| refusal("answer_from_other_installation"))?;
    if head.revocation.is_some_and(|rev| rev > sequence) {
        return Err(refusal("revoked_after_answer"));
    }

    Ok((proof, sequence))
}

/// A new designation needs the fixed question for the requesting session, answered
/// `Grant` and nothing else (CL-532); returns the recorded answer text.
pub(super) fn granted(answer: &Answer) -> Result<&'static str, Fault> {
    // load_answer verified that the caller created this request.
    let session = answer.requester.as_deref().unwrap_or_default();
    designation_grant(&answer.form, &answer.payload, session)
        .map_err(|refused| refusal(refused.reason()))?;
    Ok(GRANT.1)
}

/// The applying worker's home binding; an unregistered session refuses as such.
pub(super) async fn applicant_home(db: &mut PgConnection, session: &str) -> Result<Home, Fault> {
    home(db, session).await.map_err(|error| match error {
        Fault::Rule("UNVERIFIED_SESSION", _) => refusal("session_not_registered"),
        error => error,
    })
}

pub(super) async fn owner_change(
    db: &mut PgConnection,
    head: &Head,
    next: Option<(&str, Home)>,
    prior: Option<(String, String, i64)>,
    owner: &VerifiedOwner,
    sequence: i64,
) -> Result<(Value, EventDraft), Fault> {
    let actor = owner_actor(owner);
    let (view, event) = if let Some((session, home)) = next.as_ref() {
        set_current(
            db,
            head,
            Some(NewDesignation {
                home,
                session,
                proof: owner.proof_id(),
                answer: None,
                confirmation: sequence,
            }),
            None,
        )
        .await?;
        let view = home.view(session);
        let event = actor.event(
            &home.project,
            session,
            (
                "checklist_orchestrator_designated",
                "session",
                head.revision + 1,
            ),
            json!({"session_id":session}),
        );
        (view, event)
    } else {
        let (project, session, _) = prior.ok_or(Error::Conflict)?;
        set_current(db, head, None, Some(sequence)).await?;
        let event = actor.event(
            &project,
            &session,
            (
                "checklist_orchestrator_revoked",
                "session",
                head.revision + 1,
            ),
            json!({"prior_session_id":session}),
        );
        (Value::Null, event)
    };
    Ok((view, event))
}

pub(super) async fn already_applied(
    db: &mut PgConnection,
    head: &Head,
    home: &Home,
    caller: (&str, i64),
    project: &str,
    answer: (&str, &str),
) -> Result<bool, Fault> {
    let already_applied: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM checklist.orchestrator_designations WHERE id=$1 AND current
            AND home_project_id=$2 AND session_id=$3 AND session_generation=$4
            AND answer_project_id=$5 AND request_id=$6 AND response_id=$7)",
    )
    .bind(head.designation)
    .bind(&home.project)
    .bind(caller.0)
    .bind(caller.1)
    .bind(project)
    .bind(answer.0)
    .bind(answer.1)
    .fetch_one(&mut *db)
    .await?;
    Ok(already_applied)
}

#[derive(sqlx::FromRow)]
pub(super) struct Home {
    pub(super) project: String,
    pub(super) scope: String,
    pub(super) generation: i64,
    label: String,
}

impl Home {
    pub(super) fn view(&self, session: &str) -> Value {
        json!({"session_id":session,"project_id":self.project,"label":self.label,"active":true})
    }
}

pub(super) async fn home(db: &mut PgConnection, session: &str) -> Result<Home, Fault> {
    let home: Home = sqlx::query_as(
        "SELECT w.project_id::text AS project,w.binding_scope::text AS scope,s.authorization_generation::bigint AS generation,
                COALESCE(NULLIF(s.details->>'label',''),s.id::text) AS label
         FROM checklist.identity_broker_sessions b JOIN checklist.workspace_grants w ON w.id=b.workspace_id
         JOIN checklist.sessions s ON s.id=b.session_id
         WHERE s.id=$1 AND s.provider IN ('codex','claude','gemini','t3') AND s.native_conversation_id IS NOT NULL
         AND (b.attestation->'roles') ? 'worker' AND w.permission='write'",
    ).bind(session).fetch_optional(&mut *db).await?.ok_or_else(|| Fault::code("UNVERIFIED_SESSION"))?;
    if super::routing::live_session(db, &home.project, session, None)
        .await?
        .is_none_or(|candidate| candidate.generation != home.generation)
    {
        return Err(Fault::code("UNVERIFIED_SESSION"));
    }
    Ok(home)
}
