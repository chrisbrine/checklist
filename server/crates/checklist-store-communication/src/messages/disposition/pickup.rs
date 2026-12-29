//! Handler and Triage note pickup on claim, takeover, checkpoint, and resume.

use super::{carry_over::carry_generation, persist::queue, *};

const PICKUP_MESSAGES: &str = include_str!("../pickup_messages.sql");

/// Materialize up to 50 eligible saved notes during handler/Triage pickup.
/// A resume with its exact orchestration also materializes stale omissions
/// and carries over any newly unblocked prior-generation deliveries (CL-1024).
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
    let outcome = deliver_pickup_messages(db, &mut work, &messages, target).await?;
    if live.generation > 1 {
        let carried = carry_generation(db, session, live.generation, Some(project)).await?;
        work.events.extend(carried);
    }
    Ok(work.done(outcome))
}

async fn deliver_pickup_messages(
    db: &mut PgConnection,
    work: &mut Write<'_>,
    messages: &[(String, bool)],
    target: &routing::Target,
) -> Result<Value, Fault> {
    let mut saved = Vec::new();
    let mut missed = Vec::new();
    let mut more_saved = false;
    let mut more_missed = false;
    for (message, pending) in messages {
        let (list, more) = if *pending {
            (&mut saved, &mut more_saved)
        } else {
            (&mut missed, &mut more_missed)
        };
        if list.len() == 50 {
            *more = true;
            continue;
        }
        let Some(delivery) = queue(db, work, message, target.clone()).await? else {
            continue;
        };
        if *pending {
            materialize_pickup(db, work, message).await?;
        }
        list.push(delivery);
    }
    Ok(json!({
        "saved_notes_delivered": saved,
        "missed_notes_delivered": missed,
        "saved_note_delivery_has_more": more_saved,
        "missed_note_delivery_has_more": more_missed,
    }))
}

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
