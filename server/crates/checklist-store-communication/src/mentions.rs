use crate::{messages, write::Write};

mod preparation;
mod preview;
mod route;
use route::{Candidate, candidates, recipients, route};
use checklist_domain::{
    communication::{
        Audience, Recipient,
        mentions::{self, MAX_MENTIONS, PARSER_VERSION, Selection, Target},
    },
    identity::{Digest, identifier_valid},
};
use checklist_store_projects::{Fault, id};
use checklist_store_routing::routing;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeMap;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Prepare {
    task_id: Option<String>,
    triage_id: Option<String>,
    audience: Option<Audience>,
    #[serde(default, deserialize_with = "recipient_field")]
    recipient: Option<Recipient>,
    body: String,
    reply_to: Option<String>,
    #[serde(default)]
    selections: Vec<Selection>,
}

fn recipient_field<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Recipient>, D::Error> {
    Recipient::deserialize(d).map(Some)
}

#[derive(Deserialize, Serialize)]
struct Plan {
    incarnation: Uuid,
    sender: Value,
    body_sha256: Digest,
    parser: String,
    #[serde(default)]
    task_id: Option<String>,
    #[serde(default)]
    triage_id: Option<String>,
    #[serde(default)]
    audience: Option<String>,
    #[serde(default)]
    explicit: Option<String>,
    reply_to: Option<String>,
    message_id: String,
    targets: Vec<Target>,
    recipients_sha256: Digest,
}

#[derive(Clone, Copy)]
pub(super) struct RouteScope<'a> {
    pub(super) task: Option<&'a str>,
    pub(super) triage: Option<&'a str>,
    pub(super) audience: Option<Audience>,
    pub(super) explicit: Option<&'a str>,
    pub(super) reply_to: Option<&'a str>,
}

pub async fn prepare(
    db: &mut PgConnection,
    work: &Write<'_>,
    args: &Value,
) -> Result<Value, Fault> {
    let mut input: Prepare =
        serde_json::from_value(args.clone()).map_err(|_| Fault::code("INVALID_INPUT"))?;
    let explicit = match &input.recipient {
        Some(Recipient::Session { session_id }) => Some(id(&json!(session_id))?.to_owned()),
        None => None,
    };
    preparation::validate(&input, explicit.as_deref())?;
    verify_prepare_subjects(db, work.project, &input).await?;
    let tokens = parse(&input.body)?;
    let selected = preparation::selections(&tokens, std::mem::take(&mut input.selections))?;
    let queries: Vec<_> = tokens.iter().map(|token| token.query).collect();
    let choices = candidates(db, work.project, &queries).await?;
    let (results, targets, unresolved) = preparation::resolve(tokens, &choices, selected)?;
    let body_sha256 = Digest::hash(input.body.as_bytes());
    let mut result = json!({
        "body_sha256": body_sha256,
        "parser": PARSER_VERSION,
        "tokens": results,
        "delivery_capability": "pickup_only",
        "push_available": false,
        "state": if unresolved { "needs_selection" } else if targets.is_empty() { "untagged" } else { "prepared" },
    });
    if unresolved {
        return Ok(result);
    }
    let summary = preview::build(db, work, &input, explicit.as_deref(), &targets).await?;
    attach_preview_fields(&mut result, &summary);
    save_plan(
        db,
        work,
        &input,
        explicit,
        (body_sha256, targets, &summary.route),
        &mut result,
    )
    .await?;
    Ok(result)
}

async fn verify_prepare_subjects(
    db: &mut PgConnection,
    project: &str,
    input: &Prepare,
) -> Result<(), Fault> {
    if let Some(task_id) = input.task_id.as_deref() {
        if messages::ticket(db, project, task_id).await?["trashed"] == true {
            return Err(Fault::code("NOT_FOUND"));
        }
        messages::ordinary_reply_scope(db, project, task_id, input.reply_to.as_deref()).await?;
    }
    if let Some(triage_id) = input.triage_id.as_deref() {
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM checklist.triages WHERE project_id=$1 AND id=$2)",
        )
        .bind(project)
        .bind(triage_id)
        .fetch_one(db)
        .await?;
        if !exists {
            return Err(Fault::code("NOT_FOUND"));
        }
    }
    Ok(())
}

fn attach_preview_fields(result: &mut Value, summary: &preview::PreviewSummary) {
    result["recipients"] = json!(summary.recipients);
    result["exclusions"] = json!(summary.exclusions);
    result["no_current_recipient"] = json!(summary.no_current_recipient);
    result["expected_delivery_status"] = json!(summary.expected_delivery_status);
    result["delivery_capability"] = json!(summary.delivery_capability);
    result["push_available"] = json!(false);
}

async fn save_plan(
    db: &mut PgConnection,
    work: &Write<'_>,
    input: &Prepare,
    explicit: Option<String>,
    (body_sha256, targets, resolved): (Digest, Vec<Target>, &routing::Route),
    result: &mut Value,
) -> Result<(), Fault> {
    let plan = Plan {
        incarnation: incarnation(db).await?,
        sender: sender(db, work).await?,
        body_sha256,
        parser: PARSER_VERSION.into(),
        task_id: input.task_id.clone(),
        triage_id: input.triage_id.clone(),
        audience: input.audience.map(|a| a.wire().to_owned()),
        explicit,
        reply_to: input.reply_to.clone(),
        message_id: Uuid::new_v4().to_string(),
        targets,
        recipients_sha256: recipients(resolved)?,
    };
    let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let expires: f64 = sqlx::query_scalar(
        "INSERT INTO checklist.workflow_records(id,project_id,task_id,family,revision,state,actor,created_at,details)
         VALUES($1,$2,$3,'ordinary_mention_plan',1,'prepared',$4,clock_timestamp(),$5)
         RETURNING extract(epoch FROM created_at+interval '5 minutes')::double precision",
    )
    .bind(&token)
    .bind(work.project)
    .bind(&input.task_id)
    .bind(&work.actor.principal)
    .bind(json!(plan))
    .fetch_one(db)
    .await?;
    result["mention_target"] = json!(token);
    result["expires_at"] = json!(expires);
    if !plan.targets.is_empty() {
        result["references"] = json!(plan.targets);
    }
    Ok(())
}

pub(crate) fn require_unmentioned(body: &str) -> Result<(), Fault> {
    if parse(body)?.is_empty() {
        Ok(())
    } else {
        Err(Fault::code("MENTION_PREPARATION_REQUIRED"))
    }
}

fn parse(body: &str) -> Result<Vec<mentions::Token<'_>>, Fault> {
    mentions::parse(body).map_err(|_| Fault::code("MENTION_SYNTAX"))
}

pub(crate) struct PreparedRoute {
    pub route: routing::Route,
    pub references: Value,
}

pub(crate) struct ConsumeInput<'a> {
    pub task: Option<&'a str>,
    pub triage: Option<&'a str>,
    pub audience: Option<Audience>,
    pub explicit: Option<&'a str>,
    pub reply_to: Option<&'a str>,
    pub body: &'a str,
    pub token: &'a str,
}

pub(crate) async fn consume(
    db: &mut PgConnection,
    work: &Write<'_>,
    input: ConsumeInput<'_>,
) -> Result<PreparedRoute, Fault> {
    let stored: Value = sqlx::query_scalar(
        "SELECT details FROM checklist.workflow_records
         WHERE project_id=$1 AND id=$2 AND family='ordinary_mention_plan'
           AND task_id IS NOT DISTINCT FROM $3 AND actor=$4
           AND state='prepared' AND created_at+interval '5 minutes'>clock_timestamp() FOR UPDATE",
    )
    .bind(work.project)
    .bind(input.token)
    .bind(input.task)
    .bind(&work.actor.principal)
    .fetch_optional(&mut *db)
    .await?
    .ok_or_else(|| Fault::code("RECIPIENT_CHANGED"))?;
    let plan: Plan =
        serde_json::from_value(stored).map_err(|_| Fault::code("RECIPIENT_CHANGED"))?;
    let current_inc = incarnation(db).await?;
    let current_sender = sender(db, work).await?;
    preparation::verify_plan(&plan, &input, current_inc, &current_sender)?;
    let mut route = route(
        db,
        work,
        RouteScope {
            task: input.task,
            triage: input.triage,
            audience: input.audience,
            explicit: input.explicit,
            reply_to: input.reply_to,
        },
        &plan.targets,
    )
    .await?;
    if (input.explicit.is_some() && route.targets.is_empty())
        || recipients(&route)? != plan.recipients_sha256
    {
        return Err(Fault::code("RECIPIENT_CHANGED"));
    }
    mark_plan_used(db, work.project, input.token).await?;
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

async fn mark_plan_used(db: &mut PgConnection, project: &str, token: &str) -> Result<(), Fault> {
    let changed = sqlx::query(
        "UPDATE checklist.workflow_records SET state='used',revision=revision+1
         WHERE project_id=$1 AND id=$2 AND family='ordinary_mention_plan' AND state='prepared'",
    )
    .bind(project)
    .bind(token)
    .execute(db)
    .await?
    .rows_affected();
    if changed != 1 {
        return Err(Fault::code("RECIPIENT_CHANGED"));
    }
    Ok(())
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
