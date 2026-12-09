use super::*;
mod phases;
use checklist_domain::communication::grants_all_projects;
use checklist_domain::identity::Audience;
use checklist_store_routing::designation::current;

pub async fn current_designation(
    db: &mut PgConnection,
    caller: &Subject,
) -> Result<Option<Designation>, checklist_store_projects::ReadError> {
    if caller.audience != Audience::Agent {
        return Err(Error::Unauthorized.into());
    }
    Ok(
        current(db, caller.id.as_str(), Some(caller.generation), None)
            .await?
            .map(|(grant, _)| grant),
    )
}

pub(super) async fn worker(
    db: &mut PgConnection,
    caller: &Subject,
    method: &str,
) -> Result<Actor, Fault> {
    if caller.audience != Audience::Agent {
        return Err(Fault::code("FORBIDDEN"));
    }
    let (_, live) = current(
        db,
        caller.id.as_str(),
        Some(caller.generation),
        Some(method),
    )
    .await?
    .ok_or_else(|| Fault::code("FORBIDDEN"))?;
    let grant = live.grant();
    Ok(Actor {
        grant: Some(grant),
        principal: live.principal,
        session: Some(live.session_id),
        generation: Some(live.generation),
        proof: None,
        kind: "worker",
    })
}

#[derive(sqlx::FromRow)]
struct Head {
    revision: i64,
    confirmation: Option<i64>,
    revocation: Option<i64>,
    designation: Option<Uuid>,
}

async fn lock_head(db: &mut PgConnection) -> Result<Head, Fault> {
    sqlx::query("INSERT INTO checklist.orchestrator_head(singleton,revision,grant_id) VALUES(true,0,$1) ON CONFLICT DO NOTHING")
        .bind(Uuid::new_v4()).execute(&mut *db).await?;
    Ok(sqlx::query_as(
        "SELECT revision,confirmation_seq AS confirmation,last_revocation_seq AS revocation,
               current_designation_id AS designation FROM checklist.orchestrator_head FOR UPDATE",
    )
    .fetch_one(db)
    .await?)
}

#[derive(sqlx::FromRow)]
struct Home {
    project: String,
    scope: String,
    generation: i64,
}

async fn home(db: &mut PgConnection, session: &str) -> Result<Home, Fault> {
    let home: Home = sqlx::query_as(
        "SELECT w.project_id::text AS project,w.binding_scope::text AS scope,s.authorization_generation::bigint AS generation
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

#[derive(sqlx::FromRow)]
struct Answer {
    task: Option<String>,
    requester: Option<String>,
    requester_generation: Option<i64>,
    state: String,
    form: Value,
    details: Value,
    form_revision: i64,
    response_revision: i64,
    payload: Value,
    origin: String,
    proof: Option<Uuid>,
    event: Option<i64>,
}

fn refusal(reason: &str) -> Fault {
    changed("ORCHESTRATOR_DESIGNATION_ANSWER_REFUSED", reason)
}

pub(super) async fn apply_answer(
    db: &mut PgConnection,
    work: &mut Write<'_>,
    args: &Value,
) -> Result<Value, Fault> {
    if !args.as_object().is_some_and(|o| {
        o.keys()
            .all(|k| matches!(k.as_str(), "request_id" | "response_id"))
    }) {
        return Err(Fault::code("INVALID_INPUT"));
    }
    let (session, generation) = work.actor.worker()?;
    let request = required_id(args, "request_id")?;
    let response = required_id(args, "response_id")?;
    let home = home(db, session).await.map_err(|error| match error {
        Fault::Rule("UNVERIFIED_SESSION", _) => refusal("session_not_registered"),
        error => error,
    })?;
    let head = lock_head(db).await?;
    let answer = phases::load_answer(db, work, request, response, session, generation).await?;
    let (grant, proof, sequence) =
        phases::validate_answer(db, work.project, request, response, &answer, &head).await?;
    let already_applied = phases::already_applied(
        db,
        &head,
        &home,
        (session, generation),
        work.project,
        (request, response),
    )
    .await?;
    let result = json!({"status":"designated_from_answer","request_id":request,"response_id":response,
                         "session_id":session,"already_applied":already_applied});
    if already_applied {
        return Ok(result);
    }
    if head
        .confirmation
        .is_some_and(|confirmation| confirmation > sequence)
        && head.designation.is_some()
    {
        return Err(refusal("newer_designation_exists"));
    }
    let designation = NewDesignation {
        home: &home,
        session,
        proof,
        answer: Some((work.project, request, response)),
        confirmation: sequence,
    };
    set_current(db, &head, Some(designation), None).await?;
    let entity = answer.task.as_deref().unwrap_or(session).to_owned();
    work.emit(
        &entity,
        "checklist_orchestrator_answer_applied",
        "session",
        head.revision + 1,
        json!({"request_id":request,"response_id":response,"session_id":result["session_id"],
            "origin":"agent","answer_text":grant,"home_project_id":home.project}),
    );
    Ok(result)
}

fn answer_grant<'a>(form: &'a Value, response: &'a Value) -> Option<&'a str> {
    let mut grant = None;
    for a in response["answers"].as_array()? {
        let Some(q) = form["questions"]
            .as_array()?
            .iter()
            .find(|q| q["id"] == a["question_id"])
        else {
            continue;
        };
        let values: Vec<_> = a["option_ids"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|id| {
                q["options"]
                    .as_array()?
                    .iter()
                    .find(|option| option["id"] == *id)?["label"]
                    .as_str()
            })
            .chain(
                [a["custom_text"].as_str(), a["text"].as_str()]
                    .into_iter()
                    .flatten(),
            )
            .collect();
        phases::record_grants(values, &mut grant)?;
    }
    grant
}

struct NewDesignation<'a> {
    home: &'a Home,
    session: &'a str,
    proof: Uuid,
    answer: Option<(&'a str, &'a str, &'a str)>,
    confirmation: i64,
}

async fn set_current(
    db: &mut PgConnection,
    head: &Head,
    next: Option<NewDesignation<'_>>,
    revoke: Option<i64>,
) -> Result<(), Fault> {
    if let Some(prior) = head.designation {
        sqlx::query("UPDATE checklist.orchestrator_designations SET current=false,revoked_at=clock_timestamp() WHERE id=$1 AND current")
            .bind(prior).execute(&mut *db).await?;
    }
    let id = Uuid::new_v4();
    let confirmation = next.as_ref().map(|n| n.confirmation);
    let current = if let Some(next) = next {
        let (project, request, response) = next
            .answer
            .map_or((None, None, None), |(p, q, r)| (Some(p), Some(q), Some(r)));
        sqlx::query("INSERT INTO checklist.orchestrator_designations(id,generation,revision,home_project_id,session_id,
                      session_generation,binding_scope,answer_project_id,request_id,response_id,owner_proof_id,current,authorized_at)
                  VALUES($1,$2,$2,$3,$4,$5,$6,$7,$8,$9,$10,true,clock_timestamp())")
            .bind(id).bind(head.revision+1).bind(&next.home.project).bind(next.session).bind(next.home.generation)
            .bind(&next.home.scope).bind(project).bind(request).bind(response).bind(next.proof)
            .execute(&mut *db).await?;
        Some(id)
    } else {
        None
    };
    sqlx::query(
        "UPDATE checklist.orchestrator_head SET revision=$1, grant_id=$2,current_designation_id=$3,
                      confirmation_seq=$4,last_revocation_seq=COALESCE($5,last_revocation_seq)",
    )
    .bind(head.revision + 1)
    .bind(id)
    .bind(current)
    .bind(confirmation)
    .bind(revoke)
    .execute(db)
    .await?;
    Ok(())
}

/// Signed installation-wide designation and revocation.
pub async fn set_owner(
    db: &mut PgConnection,
    args: &Value,
    owner: &VerifiedOwner,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    let draft = set_owner_inner(db, args, owner).await;
    let (result, event) = match draft {
        Ok((result, event)) => (Ok(result), event),
        Err(error) => (Err(error), None),
    };
    let mut work = TransactionWork::new(terminal(result)?);
    work.events.extend(event);
    Ok(work)
}

async fn set_owner_inner(
    db: &mut PgConnection,
    args: &Value,
    owner: &VerifiedOwner,
) -> Result<(Value, Option<EventDraft>), Fault> {
    let action = required_text(args, "action", 32)?;
    let next = match action {
        "designate" => {
            let session = required_id(args, "session_id")?;
            Some((session, home(db, session).await?))
        }
        "revoke" if args.get("session_id").is_none() => None,
        _ => return Err(Fault::code("INVALID_INPUT")),
    };
    let head = lock_head(db).await?;
    if args["expected_revision"].as_i64() != Some(head.revision) {
        return Err(Fault::code("REVISION_CONFLICT"));
    }
    let prior: Option<(String, String, i64)> = sqlx::query_as(
        "SELECT home_project_id::text,session_id::text,session_generation::bigint
         FROM checklist.orchestrator_designations WHERE id=$1 AND current",
    )
    .bind(head.designation)
    .fetch_optional(&mut *db)
    .await?;
    match (&next, &prior) {
        (None, None) => return Ok((json!({"revision":head.revision,"designation":null}), None)),
        (Some((sid, home)), Some((project, old, generation)))
            if sid == old && home.generation == *generation && home.project == *project =>
        {
            return Ok((
                json!({"revision":head.revision,"designation":{"session_id":sid,"project_id":project,"active":true}}),
                None,
            ));
        }
        _ => (),
    }
    // This command has exactly one event. Pin the shared allocator so its
    // next position records the same order as admitted owner answers.
    let sequence: i64 =
        sqlx::query_scalar("SELECT event_head+1 FROM checklist.installation FOR NO KEY UPDATE")
            .fetch_one(&mut *db)
            .await?;
    let (view, event) = phases::owner_change(db, &head, next, prior, owner, sequence).await?;
    Ok((
        json!({"revision":head.revision+1,"designation":view}),
        Some(event),
    ))
}
