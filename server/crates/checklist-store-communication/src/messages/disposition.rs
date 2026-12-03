use super::{
    persist::queue,
    reply::{Original, lock_original},
    *,
};

pub async fn ack(
    db: &mut PgConnection,
    work: &mut Write<'_>,
    args: &Value,
) -> Result<Value, Fault> {
    let (session, generation) = work.actor.worker()?;
    let recipient = routing::recipient(db, work.project, session)
        .await?
        .filter(|s| s.generation == generation)
        .ok_or_else(|| Fault::code("FORBIDDEN"))?;
    let delivery = required_id(args, "delivery_id")?;
    let stage = optional_text(args, "stage", 32)?.unwrap_or("acknowledged");
    let reaction = optional_text(args, "reaction", 32)?;
    if !matches!(stage, "acknowledged" | "addressed")
        || reaction.is_some_and(|r| {
            !matches!(
                r,
                "thumbs_up" | "thumbs_down" | "done" | "looking" | "question"
            )
        })
    {
        return Err(Fault::code("INVALID_INPUT"));
    }
    let row = acknowledgment_row(
        db,
        work.project,
        delivery,
        (session, generation),
        &recipient,
    )
    .await?;
    if row.1 == "addressed"
        && stage == "acknowledged"
        && reaction.is_none_or(|reaction| row.2["reaction"] == reaction)
    {
        return reads::delivery(db, work.project, delivery).await;
    }

    let details = acknowledgment_details(db, work, args, delivery, &row, (stage, reaction)).await?;
    let new_revision: i64 = sqlx::query_scalar(
        "UPDATE checklist.deliveries SET revision=revision+1, state=CASE WHEN state='addressed' THEN state ELSE $3 END,
            acknowledged_at=COALESCE(acknowledged_at,clock_timestamp()),updated_at=clock_timestamp(),
            details=details || $4::jsonb WHERE project_id=$1 AND id=$2 RETURNING revision::bigint",
    ).bind(work.project).bind(delivery).bind(stage).bind(details).fetch_one(&mut *db).await?;
    let event = if stage == "addressed" {
        "message_addressed"
    } else {
        "message_acknowledged"
    };
    work.emit(
        delivery,
        event,
        "delivery",
        new_revision,
        json!({"message_id":row.0}),
    );
    reads::delivery(db, work.project, delivery).await
}

pub async fn waive(
    db: &mut PgConnection,
    work: &mut Write<'_>,
    args: &Value,
) -> Result<Value, Fault> {
    work.settings_edit(db).await?;
    let original = lock_original(db, work.project, required_id(args, "message_id")?).await?;
    checklist_store_projects::revision(args, original.revision)?;
    let reason = required_text(args, "reason", 4000)?;
    save_disposition(
        db,
        work,
        &original,
        "waived",
        None,
        json!({"reason":reason}),
    )
    .await
}

pub(super) async fn save_disposition(
    db: &mut PgConnection,
    work: &mut Write<'_>,
    original: &Original,
    state: &str,
    attempt: Option<&str>,
    mut details: Value,
) -> Result<Value, Fault> {
    if !original.direction || original.origin != "owner_verified" {
        return Err(Fault::code("INVALID_INPUT"));
    }
    let task = original
        .task
        .as_deref()
        .ok_or_else(|| Fault::code("INVALID_INPUT"))?;
    let disposition = Uuid::new_v4().to_string();
    details["session_id"] = json!(work.actor.session.as_deref().unwrap_or("human"));
    details["origin"] = json!(if work.actor.proof.is_some() {
        "human_ui"
    } else {
        "agent"
    });
    if state == "waived" {
        details["waiver_kind"] = json!(if work.actor.proof.is_some() {
            "owner_waiver"
        } else {
            "agent_waiver"
        });
    }
    sqlx::query(
        "INSERT INTO checklist.direction_dispositions
            (project_id,id,revision,task_id,direction_id,attempt_id,disposition,actor,created_at,details)
         VALUES ($1,$2,1,$3,$4,$5,$6,$7,clock_timestamp(),$8)",
    ).bind(work.project).bind(&disposition).bind(task).bind(&original.id).bind(attempt)
      .bind(state).bind(&work.actor.principal).bind(&details).execute(&mut *db).await?;
    sqlx::query("UPDATE checklist.messages SET revision=revision+1,details=details || $3::jsonb WHERE project_id=$1 AND id=$2")
        .bind(work.project).bind(&original.id)
        .bind(json!({"addressed":true,"disposition_id":disposition,"disposition_state":state}))
        .execute(&mut *db).await?;
    work.emit(
        &original.id,
        if state == "addressed" {
            "direction_addressed"
        } else {
            "direction_waived"
        },
        "message",
        original.revision + 1,
        json!({"disposition_id":disposition,"task_id":task}),
    );
    Ok(
        json!({"id":disposition,"project_id":work.project,"task_id":task,"message_id":original.id,
        "state":state,"attempt_id":attempt,"actor":work.actor.principal,"revision":1}),
    )
}

async fn direction_evidence(
    db: &mut PgConnection,
    work: &Write<'_>,
    original: &Original,
    evidence: &Value,
) -> Result<String, Fault> {
    let missing = || Fault::code("DIRECTION_EVIDENCE_REQUIRED");
    let id = evidence["id"].as_str().ok_or_else(missing)?;
    let kind = evidence["kind"].as_str().ok_or_else(missing)?;
    let task = original.task.as_deref().ok_or_else(missing)?;
    let (session, generation) = work.actor.worker()?;
    let attempt: String = sqlx::query_scalar(
        "SELECT a.id::text FROM checklist.tickets t JOIN checklist.attempts a
           ON a.project_id=t.project_id AND a.task_id=t.id AND a.id=t.active_attempt_id
         WHERE t.project_id=$1 AND t.id=$2 AND a.state='active'
           AND a.session_id=$3 AND a.authorization_generation=$4 AND a.principal=$5",
    )
    .bind(work.project)
    .bind(task)
    .bind(session)
    .bind(generation)
    .bind(&work.actor.principal)
    .fetch_optional(&mut *db)
    .await?
    .ok_or_else(|| Fault::code("FORBIDDEN"))?;
    let valid: bool = match kind {
        "message" => sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM checklist.messages m JOIN checklist.messages d
                       ON d.project_id=m.project_id AND d.id=m.reply_to
              WHERE m.project_id=$1 AND m.task_id=$2 AND m.id=$3 AND m.author_session_id=$4
                AND m.author=$5 AND d.id=$6 AND m.storage_order>d.storage_order)",
        ).bind(work.project).bind(task).bind(id).bind(session).bind(&work.actor.principal)
          .bind(&original.id).fetch_one(&mut *db).await?,
        "checkpoint" => sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM checklist.workflow_records w JOIN checklist.messages m ON m.project_id=w.project_id
              WHERE w.project_id=$1 AND w.task_id=$2 AND w.id=$3 AND w.family='checkpoint'
                AND w.parent_id=$4 AND w.actor=$5 AND m.id=$6 AND w.created_at>m.created_at
                AND (w.details->'direction_ids') ? m.id::text)",
        ).bind(work.project).bind(task).bind(id).bind(&attempt).bind(&work.actor.principal)
          .bind(&original.id).fetch_one(db).await?,
        "manifest" => sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM checklist.manifests v JOIN checklist.attempts a
                ON a.project_id=v.project_id AND a.task_id=v.task_id AND a.id=v.attempt_id
              JOIN checklist.messages m ON m.project_id=v.project_id AND m.task_id=v.task_id
              WHERE v.project_id=$1 AND v.task_id=$2 AND v.id=$3 AND a.session_id=$4
                AND a.principal=$5 AND m.id=$6 AND v.created_at>m.created_at
                AND (v.details->'evidence'->'direction_ids') ? m.id::text)",
        ).bind(work.project).bind(task).bind(id).bind(session).bind(&work.actor.principal)
          .bind(&original.id).fetch_one(db).await?,
        _ => false,
    };
    if !valid {
        return Err(missing());
    }
    Ok(attempt)
}

/// Materialize up to 50 eligible saved notes during handler/Triage pickup.
/// A resume with its exact orchestration can also materialize its stale omissions.
pub async fn pickup(
    db: &mut PgConnection,
    project: &str,
    task: Option<&str>,
    triage: Option<&str>,
    session: &str,
) -> Result<TransactionWork<Value>, checklist_store_projects::ReadError> {
    checklist_store_core::lock_project_work(db, project).await?;
    let Some(live) = routing::recipient(db, project, session).await? else {
        return Err(Error::Unauthorized.into());
    };
    let route = routing::handlers(db, project, task, triage, Audience::All, None).await?;
    let Some(target) = route.targets.get(session) else {
        return Err(Error::Unauthorized.into());
    };
    if target.generation != live.generation {
        return Err(Error::Unauthorized.into());
    }
    let mut work = Write {
        project,
        actor: Actor::system(),
        events: Vec::new(),
    };
    let messages = sqlx::query_as::<_, (String, bool)>(PICKUP_MESSAGES)
        .bind(project)
        .bind(task)
        .bind(triage)
        .bind(target.role)
        .bind(session)
        .bind(live.generation)
        .fetch_all(&mut *db)
        .await?;

    let mut saved = Vec::new();
    let mut missed = Vec::new();
    let mut more_saved = false;
    let mut more_missed = false;
    for (message, pending) in &messages {
        let (list, more) = if *pending {
            (&mut saved, &mut more_saved)
        } else {
            (&mut missed, &mut more_missed)
        };
        if list.len() == 50 {
            *more = true;
            continue;
        }
        let Some(delivery) = queue(db, &mut work, message, target.clone()).await? else {
            continue;
        };
        if *pending {
            materialize_pickup(db, &mut work, message).await?;
        }
        list.push(delivery);
    }
    Ok(work.done(
        json!({"saved_notes_delivered":saved,"missed_notes_delivered":missed,
                        "saved_note_delivery_has_more":more_saved,"missed_note_delivery_has_more":more_missed}),
    ))
}

async fn acknowledgment_row(
    db: &mut PgConnection,
    project: &str,
    delivery: &str,
    address: (&str, i64),
    recipient: &routing::LiveSession,
) -> Result<(String, String, Value), Fault> {
    let (session, generation) = address;
    let row: (String, String, Value) = sqlx::query_as(
        "SELECT d.message_id::text,d.state,d.details FROM checklist.deliveries d
         JOIN checklist.messages m ON m.project_id=d.project_id AND m.id=d.message_id
         LEFT JOIN checklist.tickets t ON t.project_id=m.project_id AND t.id=m.task_id
         WHERE d.project_id=$1 AND d.id=$2 AND d.recipient_session_id=$3 AND d.recipient_generation=$4
           AND d.details->>'recipient_designation_id' IS NOT DISTINCT FROM $5::uuid::text
           AND (NOT(d.details ? 'recipient_grant') OR d.details->'recipient_grant'=jsonb_strip_nulls($6::jsonb))
           AND NOT COALESCE(t.purged,false) AND d.state IN ('queued','acknowledged','addressed') AND
             (m.conversation_id IS NULL OR EXISTS (SELECT 1 FROM checklist.conversation_participants c
                WHERE c.project_id=m.project_id AND c.conversation_id=m.conversation_id
                 AND c.session_id=$3 AND c.generation=$4)) FOR UPDATE OF d",
    )
    .bind(project)
    .bind(delivery)
    .bind(session)
    .bind(generation)
    .bind(recipient.designation.map(|fence| fence.id))
    .bind(json!(recipient.grant()))
    .fetch_optional(&mut *db)
    .await?
    .ok_or_else(|| Fault::code("FORBIDDEN"))?;
    Ok(row)
}
async fn acknowledgment_details(
    db: &mut PgConnection,
    work: &mut Write<'_>,
    args: &Value,
    delivery: &str,
    row: &(String, String, Value),
    status: (&str, Option<&str>),
) -> Result<Value, Fault> {
    let (stage, reaction) = status;
    let mut details = json!({});
    if stage == "addressed" {
        let original = lock_original(db, work.project, &row.0).await?;
        let attempt = direction_evidence(db, work, &original, &args["response_ref"]).await?;
        let disposition = save_disposition(
            db,
            work,
            &original,
            "addressed",
            Some(&attempt),
            json!({"response_ref":args["response_ref"],"delivery_id":delivery}),
        )
        .await?;
        details["disposition_id"] = disposition["id"].clone();
        details["addressed_at"] = json!(time::OffsetDateTime::now_utc().unix_timestamp());
    }
    if let Some(reaction) = reaction {
        details["reaction"] = json!(reaction);
        details["reaction_at"] = json!(time::OffsetDateTime::now_utc().unix_timestamp());
    }
    Ok(details)
}
const PICKUP_MESSAGES: &str = "WITH RECURSIVE resumed AS (
            SELECT o.id,o.triage_id,o.authorization_generation,o.details,ARRAY[o.id] AS ancestry
            FROM checklist.triage_orchestrations o
            WHERE o.project_id=$1 AND o.triage_id=$3 AND o.session_id=$5 AND o.ended_at IS NULL
              AND o.authorization_generation=$6 AND o.state='active' AND $4='triage_orchestrator'
            UNION ALL
            SELECT o.id,o.triage_id,o.authorization_generation,o.details,r.ancestry||o.id
            FROM resumed r JOIN checklist.triage_orchestrations o
              ON o.project_id=$1 AND o.triage_id=r.triage_id AND o.session_id=$5 AND o.state='resumed'
             AND o.id=r.details->>'resumed_from_orchestration_id'
            WHERE NOT o.id=ANY(r.ancestry)
          ), eligible AS (
            SELECT m.id,m.storage_order,
               m.pickup_pending AND (m.task_id=$2 OR
                  ($3::text IS NOT NULL AND m.triage_id=$3 AND m.task_id IS NULL) OR
                  ($3::text IS NOT NULL AND EXISTS (SELECT 1 FROM checklist.triage_memberships tm
                    WHERE tm.project_id=m.project_id AND tm.task_id=m.task_id AND tm.triage_id=$3
                      AND tm.exited_at IS NULL))) AS saved,
               EXISTS (SELECT 1 FROM jsonb_array_elements(CASE
                    WHEN jsonb_typeof(m.details->'delivery_omissions')='array'
                    THEN m.details->'delivery_omissions' ELSE '[]'::jsonb END) omission
                 JOIN resumed r ON r.id=omission->>'orchestration_id' AND r.triage_id=omission->>'triage_id'
                   AND r.authorization_generation::text=omission->>'binding_authorization_generation'
                 WHERE omission->>'recipient_session_id'=$5
                   AND omission->>'state'='not_delivered_binding_stale' AND cardinality(r.ancestry)>1) AS missed
            FROM checklist.messages m
            WHERE m.project_id=$1
              AND (m.pickup_pending OR ($4='triage_orchestrator' AND m.details ? 'delivery_omissions'))
              AND m.author_session_id IS DISTINCT FROM $5
              AND (m.requires_action OR m.effective_audience='all' OR
                   m.effective_audience=CASE WHEN $4='triage_orchestrator' THEN 'orchestrator' ELSE 'holder' END)
              AND NOT EXISTS (SELECT 1 FROM checklist.deliveries d WHERE d.project_id=m.project_id
                             AND d.message_id=m.id AND d.recipient_session_id=$5)
          ), selected AS (
            (SELECT id,true AS saved,storage_order FROM eligible WHERE saved ORDER BY storage_order LIMIT 51)
            UNION ALL
            (SELECT id,false AS saved,storage_order FROM eligible WHERE missed AND NOT COALESCE(saved,false)
               ORDER BY storage_order LIMIT 51)
          )
          SELECT id::text,saved FROM selected ORDER BY storage_order";

async fn materialize_pickup(
    db: &mut PgConnection,
    work: &mut Write<'_>,
    message: &str,
) -> Result<(), Error> {
    let revision: i64 = sqlx::query_scalar(
        "UPDATE checklist.messages SET pickup_pending=false,revision=revision+1
                 WHERE project_id=$1 AND id=$2 RETURNING revision::bigint",
    )
    .bind(work.project)
    .bind(message)
    .fetch_one(&mut *db)
    .await?;
    work.emit(
        message,
        "message_pickup_materialized",
        "message",
        revision,
        json!({}),
    );
    Ok(())
}
