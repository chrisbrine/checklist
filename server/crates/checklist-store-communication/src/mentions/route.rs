//! Mention candidate lookup, scoped route assembly, and recipient digesting.

use super::{RouteScope, Target};
use crate::write::Write;
use checklist_domain::{communication::Audience, identity::Digest};
use checklist_store_projects::Fault;
use checklist_store_routing::routing;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeSet;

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
    for (session_id, provider, label) in sessions {
        let Some(current) =
            routing::live_session(db, project, &session_id, Some("session_inbox")).await?
        else {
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
    let sender = work.actor.session.as_deref();
    if let Some(session) = scope.explicit {
        let mut route = routing::Route::default();
        if let Some(live) = routing::recipient(db, work.project, session).await? {
            route.add(live.target("recipient", None));
        }
        return Ok(route);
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
    for target in targets {
        add_target_recipient(db, work.project, sender, target, &mut route).await?;
    }
    route.pickup &= route.targets.is_empty();
    Ok(route)
}

async fn add_target_recipient(
    db: &mut PgConnection,
    project: &str,
    sender: Option<&str>,
    target: &Target,
    route: &mut routing::Route,
) -> Result<(), Fault> {
    match target {
        Target::Ticket { task_id } => {
            let visible: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM checklist.tickets WHERE project_id=$1 AND id=$2 AND NOT purged AND NOT trashed)",
            )
            .bind(project)
            .bind(task_id)
            .fetch_one(&mut *db)
            .await?;
            if !visible {
                return Err(Fault::code("RECIPIENT_CHANGED"));
            }
            let tagged =
                routing::handlers(db, project, Some(task_id), None, Audience::Holder, sender)
                    .await?;
            for recipient in tagged.targets.into_values() {
                route.add(recipient);
            }
        }
        Target::Session {
            session_id,
            authorization_generation,
        } => {
            let live = routing::live_session(db, project, session_id, Some("session_inbox"))
                .await?
                .filter(|session| session.generation.to_string() == *authorization_generation)
                .ok_or_else(|| Fault::code("RECIPIENT_CHANGED"))?;
            route.add(live.target("mention", None));
        }
    }
    Ok(())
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
