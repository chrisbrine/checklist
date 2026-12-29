use super::*;
pub async fn handlers(
    db: &mut PgConnection,
    project: &str,
    task: Option<&str>,
    triage: Option<&str>,
    audience: Audience,
    sender: Option<&str>,
) -> Result<Route, Fault> {
    let mut route = Route::default();
    let holder_label = if let Some(task) = task {
        task_handlers(db, project, task, audience, sender, &mut route).await?
    } else {
        None
    };
    let orchestrator = orchestrator(db, project, task, triage).await?;
    route.pickup = holder_label.is_none() && orchestrator.is_none();
    if audience == Audience::Orchestrator && orchestrator.is_none() && triage.is_none() {
        return Err(Fault::code("TRIAGE_ORCHESTRATOR_REQUIRED"));
    }
    if let Some(o) = orchestrator
        && audience != Audience::Holder
        && sender != Some(o.session_id.as_str())
    {
        resolve_orchestrator(
            db,
            project,
            o,
            Some((holder_label.as_deref(), audience)),
            &mut route,
        )
        .await?;
    }
    Ok(route)
}
/// Resolve the orchestrator independently of any matching handler. The
/// transfer writer merges this copy with its own explicit recipients.
pub async fn transfer_orchestrator(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    sender: &str,
) -> Result<Route, Fault> {
    let mut route = Route::default();
    if let Some(o) = orchestrator(db, project, Some(task), None).await?
        && o.session_id != sender
    {
        resolve_orchestrator(db, project, o, None, &mut route).await?;
    }
    Ok(route)
}

async fn load_live_for<'a>(
    db: &mut PgConnection,
    project: &str,
    ids: impl Iterator<Item = &'a str>,
) -> Result<HashMap<String, LiveSession>, Fault> {
    let sids: Vec<&str> = ids
        .collect::<std::collections::HashSet<_>>()
        .into_iter()
        .collect();
    recipients_many(db, project, &sids).await
}

async fn task_handlers(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    audience: Audience,
    sender: Option<&str>,
    route: &mut Route,
) -> Result<Option<String>, Fault> {
    let mut holder_label = None;
    let handlers = sqlx::query_as::<_, Handler>(
            "WITH RECURSIVE current AS (
               SELECT a.id,a.session_id,a.authorization_generation,
                      a.parent_attempt_id,ARRAY[a.id] AS visited
               FROM checklist.tickets t JOIN checklist.attempts a
                 ON a.project_id=t.project_id AND a.task_id=t.id AND a.id=t.active_attempt_id
               WHERE t.project_id=$1 AND t.id=$2 AND a.state='active'
               UNION ALL
               SELECT a.id,a.session_id,a.authorization_generation,a.parent_attempt_id, c.visited||a.id
               FROM current c JOIN checklist.attempts a
                 ON a.project_id=$1 AND a.task_id=$2 AND a.parent_attempt_id=c.id
               WHERE a.state='active' AND NOT a.id=ANY(c.visited) AND cardinality(c.visited)<32
             ) SELECT id::text,session_id::text,authorization_generation::bigint AS generation,
                      parent_attempt_id IS NOT NULL AS child
               FROM current WHERE session_id IS NOT NULL AND authorization_generation IS NOT NULL
               ORDER BY child,session_id,id",
        ).bind(project).bind(task).fetch_all(&mut *db).await?;
    let live = load_live_for(db, project, handlers.iter().map(|h| h.session_id.as_str())).await?;
    for h in handlers {
        let Some(session) = live
            .get(&h.session_id)
            .filter(|session| session.generation == h.generation)
            .cloned()
        else {
            continue;
        };
        if holder_label.is_none() {
            holder_label = Some(session.label.clone());
        }
        if audience == Audience::Orchestrator || sender == Some(h.session_id.as_str()) {
            continue;
        }
        let role = if h.child {
            "registered_child"
        } else {
            "handler"
        };
        route.add(session.target(role, Some(h.id)));
    }
    Ok(holder_label)
}

#[derive(sqlx::FromRow)]
struct TaskHandler {
    task_id: String,
    id: String,
    session_id: String,
    generation: i64,
    child: bool,
}

pub async fn task_holders_many(
    db: &mut PgConnection,
    project: &str,
    tasks: &[&str],
    sender: Option<&str>,
) -> Result<HashMap<String, Vec<Target>>, Fault> {
    if tasks.is_empty() {
        return Ok(HashMap::new());
    }
    let rows: Vec<TaskHandler> = sqlx::query_as(include_str!("task_holders_many.sql"))
        .bind(project)
        .bind(tasks)
        .fetch_all(&mut *db)
        .await?;
    let live = load_live_for(db, project, rows.iter().map(|h| h.session_id.as_str())).await?;
    let mut by_task: HashMap<String, BTreeMap<String, Target>> = HashMap::new();
    for h in rows {
        if sender == Some(h.session_id.as_str()) {
            continue;
        }
        let Some(session) = live
            .get(&h.session_id)
            .filter(|s| s.generation == h.generation)
            .cloned()
        else {
            continue;
        };
        let role = if h.child {
            "registered_child"
        } else {
            "handler"
        };
        by_task
            .entry(h.task_id)
            .or_default()
            .entry(h.session_id)
            .or_insert_with(|| session.target(role, Some(h.id)));
    }
    Ok(by_task
        .into_iter()
        .map(|(k, v)| (k, v.into_values().collect()))
        .collect())
}
async fn orchestrator(
    db: &mut PgConnection,
    project: &str,
    task: Option<&str>,
    triage: Option<&str>,
) -> Result<Option<Orchestrator>, Fault> {
    let orchestrator = sqlx::query_as::<_, Orchestrator>(
        "SELECT o.id::text,o.triage_id::text,g.name,t.key AS task_key,o.session_id::text,
                o.authorization_generation::bigint AS generation,o.state
         FROM checklist.triage_orchestrations o JOIN checklist.triages g
           ON g.project_id=o.project_id AND g.id=o.triage_id
         LEFT JOIN checklist.tickets t ON t.project_id=o.project_id AND t.id=$2
         WHERE o.project_id=$1 AND o.ended_at IS NULL
           AND o.triage_id=COALESCE($3,(SELECT m.triage_id FROM checklist.triage_memberships m
                          WHERE m.project_id=$1 AND m.task_id=$2 AND m.exited_at IS NULL))",
    )
    .bind(project)
    .bind(task)
    .bind(triage)
    .fetch_optional(&mut *db)
    .await?;
    Ok(orchestrator)
}
async fn resolve_orchestrator(
    db: &mut PgConnection,
    project: &str,
    o: Orchestrator,
    presentation: Option<(Option<&str>, Audience)>,
    route: &mut Route,
) -> Result<(), Fault> {
    let session = recipient(db, project, &o.session_id).await?;
    if let Some(session) = session.filter(|s| s.generation == o.generation && o.state == "active") {
        add_orchestrator(route, o, session, presentation);
    } else if presentation.is_some_and(|(_, audience)| audience == Audience::Orchestrator) {
        return Err(Fault::code("RECIPIENT_CHANGED"));
    } else if !route.targets.contains_key(&o.session_id) {
        route.stale = Some(json!({
            "state":"not_delivered_binding_stale","recipient_session_id":o.session_id,
            "recipient_role":"triage_orchestrator","project_id":project,
            "triage_id":o.triage_id,"orchestration_id":o.id,
            "binding_authorization_generation":o.generation.to_string(),
            "recipient_display":o.session_id,"reason":"The Triage orchestrator binding is stale."
        }));
    }
    Ok(())
}
fn add_orchestrator(
    route: &mut Route,
    o: Orchestrator,
    session: LiveSession,
    presentation: Option<(Option<&str>, Audience)>,
) {
    route.orchestrator_session = Some(o.session_id.clone());
    if route.targets.contains_key(&o.session_id) {
        return;
    }

    let copy_label = if let (Some(key), Some((holder_label, audience))) = (o.task_key, presentation)
    {
        let label = match (holder_label, route.targets.is_empty(), audience) {
            (Some(holder), false, _) => {
                format!("Also sent to {holder}, which holds {key}.")
            }
            (Some(holder), true, Audience::Orchestrator) => {
                format!("Sent to the Triage orchestrator only; {holder} holds {key}.")
            }
            (Some(holder), true, _) => format!("Sent by {holder}, which holds {key}."),
            (None, _, _) => {
                format!("{key} has no current holder; sent to the Triage orchestrator.")
            }
        };
        let label_for_holders = format!(
            "Also sent to {}, which orchestrates {}.",
            session.label, o.name
        );
        for holder in route.targets.values_mut() {
            holder.label = Some(label_for_holders.clone());
        }
        label
    } else {
        format!("Triage note for {}.", o.name)
    };
    let mut copy = session.target("triage_orchestrator", None);
    copy.label = Some(copy_label);
    copy.triage = Some(o.triage_id);
    copy.orchestration = Some(o.id);
    route.add(copy);
}
