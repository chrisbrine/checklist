use super::{Fault, Write, messages, routing};
use checklist_domain::{
    communication::{
        Audience,
        mentions::{self, MAX_MENTIONS, PARSER_VERSION, Selection, Target},
    },
    identity::{Digest, identifier_valid},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Prepare {
    task_id: String,
    body: String,
    reply_to: Option<String>,
    #[serde(default)]
    selections: Vec<Selection>,
}

#[derive(Deserialize, Serialize)]
struct Plan {
    incarnation: Uuid,
    sender: Value,
    body_sha256: Digest,
    parser: String,
    reply_to: Option<String>,
    message_id: String,
    targets: Vec<Target>,
    recipients_sha256: Digest,
}

pub(super) async fn prepare(
    db: &mut PgConnection,
    work: &Write<'_>,
    args: &Value,
) -> Result<Value, Fault> {
    let input: Prepare =
        serde_json::from_value(args.clone()).map_err(|_| Fault::code("INVALID_INPUT"))?;
    if !identifier_valid(&input.task_id)
        || input
            .reply_to
            .as_deref()
            .is_some_and(|value| !identifier_valid(value))
        || input.body.trim().is_empty()
        || input.body.contains('\0')
        || input.selections.len() > MAX_MENTIONS
    {
        return Err(Fault::code("INVALID_INPUT"));
    }
    if messages::ticket(db, work.project, &input.task_id).await?["trashed"] == true {
        return Err(Fault::code("NOT_FOUND"));
    }
    messages::ordinary_reply_scope(db, work.project, &input.task_id, input.reply_to.as_deref())
        .await?;
    let tokens = parse(&input.body)?;
    let mut selected = BTreeMap::new();
    for entry in input.selections {
        if !tokens
            .iter()
            .any(|token| (entry.start, entry.end) == (token.start, token.end))
            || selected
                .insert((entry.start, entry.end), entry.target)
                .is_some()
        {
            return Err(Fault::code("RECIPIENT_CHANGED"));
        }
    }
    let queries: Vec<_> = tokens.iter().map(|token| token.query).collect();
    let choices = candidates(db, work.project, &queries).await?;
    let mut results = Vec::new();
    let mut targets = Vec::new();
    let mut unresolved = false;
    for token in tokens {
        let choices: Vec<_> = choices
            .iter()
            .filter(|choice| choice.queries.contains(token.query))
            .collect();
        let chosen = match selected.remove(&(token.start, token.end)) {
            Some(target) if choices.iter().any(|choice| choice.target == target) => Some(target),
            Some(_) => return Err(Fault::code("RECIPIENT_CHANGED")),
            None if choices.len() == 1 => Some(choices[0].target.clone()),
            None => None,
        };
        let mut result = json!({
            "start":token.start,"end":token.end,"query":token.query,
            "candidates":choices.iter().map(|choice| &choice.description).collect::<Vec<_>>(),
            "state":if chosen.is_some() { "resolved" } else if choices.is_empty() { "not_found" } else { "ambiguous" },
        });
        if let Some(target) = chosen {
            result["target"] = json!(target);
            if !targets.contains(&target) {
                targets.push(target);
            }
        } else {
            unresolved = true;
        }
        results.push(result);
    }
    let body_sha256 = Digest::hash(input.body.as_bytes());
    let mut result = json!({
        "body_sha256":body_sha256,"parser":PARSER_VERSION,"tokens":results,
        "delivery_capability":"pickup_only","push_available":false,
        "state":if unresolved { "needs_selection" } else if targets.is_empty() { "untagged" } else { "prepared" },
    });
    if unresolved || targets.is_empty() {
        return Ok(result);
    }
    let route = route(
        db,
        work,
        &input.task_id,
        input.reply_to.as_deref(),
        &targets,
    )
    .await?;
    let plan = Plan {
        incarnation: incarnation(db).await?,
        sender: sender(db, work).await?,
        body_sha256,
        parser: PARSER_VERSION.into(),
        reply_to: input.reply_to,
        message_id: Uuid::new_v4().to_string(),
        targets,
        recipients_sha256: recipients(&route)?,
    };
    let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let expires: f64 = sqlx::query_scalar(
        "INSERT INTO checklist.workflow_records(id,project_id,task_id,family,revision,state,actor,created_at,details)
         VALUES($1,$2,$3,'ordinary_mention_plan',1,'prepared',$4,clock_timestamp(),$5)
         RETURNING extract(epoch FROM created_at+interval '5 minutes')::double precision",
    ).bind(&token).bind(work.project).bind(&input.task_id).bind(&work.actor.principal)
        .bind(json!(plan)).fetch_one(db).await?;
    result["mention_target"] = json!(token);
    result["expires_at"] = json!(expires);
    result["references"] = json!(plan.targets);
    Ok(result)
}

pub(super) fn require_unmentioned(body: &str) -> Result<(), Fault> {
    if parse(body)?.is_empty() {
        Ok(())
    } else {
        Err(Fault::code("MENTION_PREPARATION_REQUIRED"))
    }
}

fn parse(body: &str) -> Result<Vec<mentions::Token<'_>>, Fault> {
    mentions::parse(body).map_err(|_| Fault::code("MENTION_SYNTAX"))
}

pub(super) struct PreparedRoute {
    pub route: routing::Route,
    pub references: Value,
}

pub(super) async fn consume(
    db: &mut PgConnection,
    work: &Write<'_>,
    task: &str,
    reply_to: Option<&str>,
    body: &str,
    token: &str,
) -> Result<PreparedRoute, Fault> {
    let stored: Value = sqlx::query_scalar(
        "SELECT details FROM checklist.workflow_records
         WHERE project_id=$1 AND task_id=$2 AND id=$3 AND family='ordinary_mention_plan' AND actor=$4
           AND state='prepared' AND created_at+interval '5 minutes'>clock_timestamp() FOR UPDATE",
    ).bind(work.project).bind(task).bind(token).bind(&work.actor.principal)
        .fetch_optional(&mut *db).await?.ok_or_else(|| Fault::code("RECIPIENT_CHANGED"))?;
    let plan: Plan =
        serde_json::from_value(stored).map_err(|_| Fault::code("RECIPIENT_CHANGED"))?;
    if plan.body_sha256 != Digest::hash(body.as_bytes())
        || plan.parser != PARSER_VERSION
        || plan.reply_to.as_deref() != reply_to
        || plan.incarnation != incarnation(db).await?
        || plan.sender != sender(db, work).await?
        || plan.targets.is_empty()
        || plan.targets.len() > MAX_MENTIONS
    {
        return Err(Fault::code("RECIPIENT_CHANGED"));
    }
    let mut route = route(db, work, task, reply_to, &plan.targets).await?;
    if recipients(&route)? != plan.recipients_sha256 {
        return Err(Fault::code("RECIPIENT_CHANGED"));
    }
    let changed = sqlx::query(
        "UPDATE checklist.workflow_records SET state='used',revision=revision+1
         WHERE project_id=$1 AND id=$2 AND family='ordinary_mention_plan' AND state='prepared'",
    )
    .bind(work.project)
    .bind(token)
    .execute(db)
    .await?
    .rows_affected();
    if changed != 1 {
        return Err(Fault::code("RECIPIENT_CHANGED"));
    }
    route.message_id = Some(plan.message_id);
    let references: Vec<_> = plan
        .targets
        .into_iter()
        .map(|target| {
            let mut value = json!(target);
            value["project_id"] = json!(work.project);
            value
        })
        .collect();
    Ok(PreparedRoute {
        route,
        references: json!(references),
    })
}

async fn incarnation(db: &mut PgConnection) -> Result<Uuid, Fault> {
    Ok(
        sqlx::query_scalar("SELECT incarnation FROM checklist.installation")
            .fetch_one(db)
            .await?,
    )
}

async fn sender(db: &mut PgConnection, work: &Write<'_>) -> Result<Value, Fault> {
    if let Some(proof) = work.actor.proof {
        Ok(sqlx::query_scalar(
            "SELECT jsonb_build_array(p.device_id,p.device_generation,g.generation)
             FROM checklist.owner_proofs p JOIN checklist.project_grants g
               ON g.project_id=p.project_id AND g.issuer_id=p.device_id
             WHERE p.challenge_id=$1 AND g.revoked_at IS NULL",
        )
        .bind(proof)
        .fetch_one(db)
        .await?)
    } else {
        Ok(json!([
            work.actor.session,
            work.actor.generation,
            work.actor.grant
        ]))
    }
}

struct Candidate {
    target: Target,
    queries: BTreeSet<String>,
    description: Value,
}

async fn candidates(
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
    let sessions: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT s.id::text,s.provider,COALESCE(s.details->>'label',initcap(s.provider)||' · '||left(s.id::text,8)) AS label
         FROM checklist.sessions s JOIN checklist.session_projects sp ON sp.session_id=s.id
         WHERE sp.project_id=$1 AND sp.status='active'
           AND (s.id=ANY($2::text[]) OR COALESCE(s.details->>'label',initcap(s.provider)||' · '||left(s.id::text,8))=ANY($2::text[]))
         ORDER BY s.id",
    ).bind(project).bind(queries).fetch_all(&mut *db).await?;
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

async fn route(
    db: &mut PgConnection,
    work: &Write<'_>,
    task: &str,
    reply_to: Option<&str>,
    targets: &[Target],
) -> Result<routing::Route, Fault> {
    let sender = work.actor.session.as_deref();
    let mut route =
        routing::handlers(db, work.project, Some(task), None, Audience::All, sender).await?;
    if reply_to.is_some() {
        route.targets.clear();
        route.stale = None;
    }
    for target in targets {
        match target {
            Target::Ticket { task_id } => {
                let visible: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT FROM checklist.tickets WHERE project_id=$1 AND id=$2 AND NOT purged AND NOT trashed)",
                ).bind(work.project).bind(task_id).fetch_one(&mut *db).await?;
                if !visible {
                    return Err(Fault::code("RECIPIENT_CHANGED"));
                }
                let tagged = routing::handlers(
                    db,
                    work.project,
                    Some(task_id),
                    None,
                    Audience::Holder,
                    sender,
                )
                .await?;
                for recipient in tagged.targets.into_values() {
                    route.add(recipient);
                }
            }
            Target::Session {
                session_id,
                authorization_generation,
            } => {
                let live =
                    routing::live_session(db, work.project, session_id, Some("session_inbox"))
                        .await?
                        .filter(|session| {
                            session.generation.to_string() == *authorization_generation
                        })
                        .ok_or_else(|| Fault::code("RECIPIENT_CHANGED"))?;
                route.add(live.target("mention", None));
            }
        }
    }
    route.pickup &= route.targets.is_empty();
    Ok(route)
}

fn recipients(route: &routing::Route) -> Result<Digest, Fault> {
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
