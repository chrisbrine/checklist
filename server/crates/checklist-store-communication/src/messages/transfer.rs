use super::persist::{Note, append};
use super::*;
use checklist_domain::communication::{TRANSFER_NOTICE_KEY, TransferNotice};
use std::collections::BTreeMap;

/// Deliver a work transfer notice to explicit recipients and/or the Triage
/// orchestrator via the protected writer, never to the author.
pub async fn deliver_transfer_notice(
    db: &mut PgConnection,
    mut work: TransactionWork<Value>,
) -> Result<TransactionWork<Value>, checklist_store_projects::ReadError> {
    match deliver(db, &mut work).await {
        Ok(()) => Ok(work),
        Err(Fault::Rule(..)) => Err(Error::Conflict.into()),
        Err(Fault::Store(error)) => Err(error.into()),
    }
}

async fn deliver(db: &mut PgConnection, work: &mut TransactionWork<Value>) -> Result<(), Fault> {
    let raw = work
        .outcome
        .as_object_mut()
        .and_then(|r| r.remove(TRANSFER_NOTICE_KEY));
    let Some(raw) = raw else { return Ok(()) };
    let n: TransferNotice =
        serde_json::from_value(raw).map_err(|_| Fault::Store(Error::InvalidInput))?;
    let (holders, observer) = split_routes(db, &n).await?;
    let mut w = Write {
        project: &n.project_id,
        actor: Actor {
            principal: n.author.clone(),
            session: Some(n.author_session_id.clone()),
            generation: Some(n.author_generation),
            proof: None,
            grant: None,
            kind: "worker",
        },
        events: Vec::new(),
    };
    let entries = if n.same_holder_recovery {
        deliver_recovery(db, &mut w, &n, observer).await?
    } else if let Some(obs) = n.observer_body.as_deref() {
        deliver_split(db, &mut w, &n, (holders, observer), obs).await?
    } else {
        let mut route = observer;
        route.targets.extend(holders.targets);
        let d = json!({"work_role_change":true,"protected_notice":n.kind.notice().wire()});
        vec![write_notice(db, &mut w, &n, (&n.body, route, d)).await?]
    };
    work.outcome[n.kind.reply_key()] = json!(entries);
    work.events.extend(w.events);
    Ok(())
}

async fn deliver_recovery(
    db: &mut PgConnection,
    w: &mut Write<'_>,
    n: &TransferNotice,
    mut obs: routing::Route,
) -> Result<Vec<Value>, Fault> {
    let existing = unread_recoveries(db, n, &obs.targets).await?;
    let (mut deduped, mut kept) = (Vec::new(), BTreeMap::new());
    for (s, t) in obs.targets {
        if let Some(id) = existing.get(&(s.clone(), t.generation)) {
            deduped.push(id.clone());
        } else {
            kept.insert(s, t);
        }
    }
    obs.targets = kept;
    if obs.targets.is_empty() && obs.stale.is_none() && !deduped.is_empty() {
        let f = |id| json!({"message_id":id,"delivery_status":"deduplicated","deduplicated":true,"deliveries":[]});
        return Ok(deduped.into_iter().map(f).collect());
    }
    let k = n.kind.notice().wire();
    let d = json!({"work_role_change":false,"protected_notice":k,"takeover_kind":"same_holder_recovery","takeover_audience":"observer"});
    Ok(vec![write_notice(db, w, n, (&n.body, obs, d)).await?])
}

async fn deliver_split(
    db: &mut PgConnection,
    w: &mut Write<'_>,
    n: &TransferNotice,
    (holders, obs): (routing::Route, routing::Route),
    obs_body: &str,
) -> Result<Vec<Value>, Fault> {
    let k = n.kind.notice().wire();
    let d = |a| json!({"work_role_change":true,"protected_notice":k,"takeover_audience":a});
    let mut out = vec![write_notice(db, w, n, (&n.body, holders, d("displaced_holder"))).await?];
    if !obs.targets.is_empty() || obs.stale.is_some() {
        out.push(write_notice(db, w, n, (obs_body, obs, d("observer"))).await?);
    }
    Ok(out)
}

async fn write_notice(
    db: &mut PgConnection,
    w: &mut Write<'_>,
    n: &TransferNotice,
    (body, route, details): (&str, routing::Route, Value),
) -> Result<Value, Fault> {
    let note = Note {
        body,
        task: Some(&n.task_id),
        triage: None,
        epic: None,
        kind: "note",
        audience: None,
        direction: false,
        reply_to: None,
        conversation: None,
        details,
        content_source: None,
    };
    let m = append(db, w, note, route).await?;
    let (id, st, del) = (&m["id"], &m["delivery_status"], &m["deliveries"]);
    Ok(json!({"message_id":id,"delivery_status":st,"deliveries":del}))
}

async fn unread_recoveries(
    db: &mut PgConnection,
    n: &TransferNotice,
    targets: &BTreeMap<String, routing::Target>,
) -> Result<std::collections::HashMap<(String, i64), String>, Fault> {
    if targets.is_empty() {
        return Ok(std::collections::HashMap::new());
    }
    let (sids, gens): (Vec<&str>, Vec<i64>) = targets
        .iter()
        .map(|(s, t)| (s.as_str(), t.generation))
        .unzip();
    let rows: Vec<(String, i64, String)> = sqlx::query_as(
        "SELECT d.recipient_session_id::text, d.recipient_generation::bigint, max(m.id::text)
         FROM checklist.messages m
         JOIN checklist.deliveries d ON d.project_id=m.project_id AND d.message_id=m.id
         JOIN unnest($4::text[], $5::bigint[]) AS u(session_id, generation)
           ON d.recipient_session_id=u.session_id AND d.recipient_generation=u.generation
         WHERE m.project_id=$1 AND m.task_id=$2 AND m.author_session_id=$3
           AND m.details->>'takeover_kind'='same_holder_recovery' AND d.state='queued'
         GROUP BY d.recipient_session_id, d.recipient_generation",
    )
    .bind(&n.project_id)
    .bind(&n.task_id)
    .bind(&n.author_session_id)
    .bind(&sids)
    .bind(&gens)
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().map(|(s, g, id)| ((s, g), id)).collect())
}

async fn split_routes(
    db: &mut PgConnection,
    n: &TransferNotice,
) -> Result<(routing::Route, routing::Route), Fault> {
    let (p, author) = (n.project_id.as_str(), n.author_session_id.as_str());
    let mut obs = routing::transfer_orchestrator(db, p, &n.task_id, author).await?;
    let mut holders = routing::Route::default();
    let sids: Vec<&str> = n
        .recipients
        .iter()
        .filter(|r| r.session_id != author)
        .map(|r| r.session_id.as_str())
        .collect();
    let live_map = routing::recipients_many(db, p, &sids).await?;
    for r in &n.recipients {
        if r.session_id == author {
            continue;
        }
        let Some(live) = live_map
            .get(&r.session_id)
            .filter(|l| l.generation == r.generation)
            .cloned()
        else {
            continue;
        };
        obs.targets.remove(&r.session_id);
        let stale_match = |s: &Value| s["recipient_session_id"] == r.session_id;
        if obs.stale.as_ref().is_some_and(stale_match) {
            obs.stale = None;
        }
        let t = live.target(n.kind.recipient_role(), r.attempt_id.clone());
        holders.targets.insert(r.session_id.clone(), t);
    }
    Ok((holders, obs))
}
