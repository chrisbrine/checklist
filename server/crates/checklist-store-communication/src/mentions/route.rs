//! Mention candidate lookup, scoped route assembly, and recipient digesting.

use super::{RouteScope, Target};
use crate::write::Write;
use checklist_domain::identity::Digest;
use checklist_store_projects::Fault;
use checklist_store_routing::routing;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::{BTreeSet, HashMap, HashSet};

pub(super) struct Candidate {
    pub(super) target: Target,
    pub(super) queries: BTreeSet<String>,
    pub(super) description: Value,
}

pub(super) async fn candidates(
    db: &mut PgConnection,
    project: &str,
    queries: &[&str],
) -> Result<Vec<Candidate>, Fault> {
    if queries.is_empty() {
        return Ok(Vec::new());
    }
    let mut matches = Vec::new();
    let tickets: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT id::text,key,title FROM checklist.tickets
         WHERE project_id=$1 AND key=ANY($2::text[]) AND NOT purged AND NOT trashed ORDER BY id",
    )
    .bind(project)
    .bind(queries)
    .fetch_all(&mut *db)
    .await?;
    for (task_id, key, title) in tickets {
        let target = Target::Ticket { task_id };
        let description = json!({"target":target,"project_id":project,"key":key,"title":title});
        matches.push(Candidate {
            target,
            queries: [key].into(),
            description,
        });
    }
    let sessions: Vec<(String, String, String)> =
        sqlx::query_as(include_str!("../mentions_candidates.sql"))
            .bind(project)
            .bind(queries)
            .fetch_all(&mut *db)
            .await?;
    let sids: Vec<&str> = sessions.iter().map(|(id, _, _)| id.as_str()).collect();
    let live = routing::live_sessions(db, project, &sids, Some("session_inbox")).await?;
    for (session_id, provider, label) in sessions {
        let Some(current) = live.get(&session_id) else {
            continue;
        };
        let target = Target::Session {
            session_id: session_id.clone(),
            authorization_generation: current.generation.to_string(),
        };
        let description =
            json!({"target":target,"project_id":project,"provider":provider,"label":label});
        matches.push(Candidate {
            target,
            queries: [session_id, label].into(),
            description,
        });
    }
    matches.sort_by_cached_key(|choice| json!(choice.target).to_string());
    Ok(matches)
}

pub(super) async fn route(
    db: &mut PgConnection,
    work: &Write<'_>,
    scope: RouteScope<'_>,
    targets: &[Target],
) -> Result<routing::Route, Fault> {
    Ok(route_with_holders(db, work, scope, targets).await?.0)
}

pub(super) async fn route_with_holders(
    db: &mut PgConnection,
    work: &Write<'_>,
    scope: RouteScope<'_>,
    targets: &[Target],
) -> Result<(routing::Route, HashMap<String, Vec<routing::Target>>), Fault> {
    let sender = work.actor.session.as_deref();
    if let Some(session) = scope.explicit {
        let mut route = routing::Route::default();
        if let Some(live) = routing::recipient(db, work.project, session).await? {
            route.add(live.target("recipient", None));
        }
        return Ok((route, HashMap::new()));
    }
    let mut route = routing::handlers(
        db,
        work.project,
        scope.task,
        scope.triage.filter(|_| scope.task.is_none()),
        scope.audience.unwrap_or_default(),
        sender,
    )
    .await?;
    if scope.reply_to.is_some() && !targets.is_empty() {
        route.targets.clear();
        route.stale = None;
    }
    let holders = apply_targets(db, work.project, sender, targets, &mut route).await?;
    route.pickup &= route.targets.is_empty();
    Ok((route, holders))
}

fn partition_targets(targets: &[Target]) -> (Vec<&str>, Vec<&str>) {
    let (mut tids, mut sids) = (BTreeSet::new(), BTreeSet::new());
    for target in targets {
        match target {
            Target::Ticket { task_id } => {
                tids.insert(task_id.as_str());
            }
            Target::Session { session_id, .. } => {
                sids.insert(session_id.as_str());
            }
        }
    }
    (tids.into_iter().collect(), sids.into_iter().collect())
}

async fn apply_targets(
    db: &mut PgConnection,
    project: &str,
    sender: Option<&str>,
    targets: &[Target],
    route: &mut routing::Route,
) -> Result<HashMap<String, Vec<routing::Target>>, Fault> {
    if targets.is_empty() {
        return Ok(HashMap::new());
    }
    let (task_vec, sess_vec) = partition_targets(targets);
    let visible: HashSet<String> = if task_vec.is_empty() {
        HashSet::new()
    } else {
        sqlx::query_scalar(
            "SELECT id::text FROM checklist.tickets
             WHERE project_id=$1 AND id=ANY($2::text[]) AND NOT purged AND NOT trashed",
        )
        .bind(project)
        .bind(&task_vec)
        .fetch_all(&mut *db)
        .await?
        .into_iter()
        .collect()
    };
    let holders = routing::task_holders_many(db, project, &task_vec, sender).await?;
    let live = routing::live_sessions(db, project, &sess_vec, Some("session_inbox")).await?;
    for target in targets {
        apply_one_target(target, &visible, &holders, &live, route)?;
    }
    Ok(holders)
}

fn apply_one_target(
    target: &Target,
    visible: &HashSet<String>,
    holders: &HashMap<String, Vec<routing::Target>>,
    live: &HashMap<String, routing::LiveSession>,
    route: &mut routing::Route,
) -> Result<(), Fault> {
    match target {
        Target::Ticket { task_id } => {
            if !visible.contains(task_id) {
                return Err(Fault::code("RECIPIENT_CHANGED"));
            }
            holders
                .get(task_id)
                .into_iter()
                .flatten()
                .for_each(|r| route.add(r.clone()));
            Ok(())
        }
        Target::Session {
            session_id,
            authorization_generation,
        } => {
            let s = live
                .get(session_id)
                .filter(|s| s.generation.to_string() == *authorization_generation)
                .cloned()
                .ok_or_else(|| Fault::code("RECIPIENT_CHANGED"))?;
            route.add(s.target("mention", None));
            Ok(())
        }
    }
}

pub(super) fn recipients(route: &routing::Route) -> Result<Digest, Fault> {
    let current: Vec<_> = route
        .targets
        .values()
        .map(|target| {
            json!([
                target.session,
                target.generation,
                target.role,
                target.attempt,
                target.grant,
                target.triage
            ])
        })
        .collect();
    Ok(Digest::canonical(&(current, route.pickup, &route.stale))?)
}
