use super::{RETENTION_JOB_KIND, event, success};
use crate::{
    Error,
    admission::{CommandOutcome, ReceiptBody, Terminal, TransactionWork},
    identity::VerifiedOwner,
};
use checklist_domain::backup_records::Rule;
use serde_json::{Value, json};
use sqlx::PgConnection;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

#[derive(sqlx::FromRow)]
pub(super) struct Confirmation {
    pub id: Uuid,
    source: String,
    response_id: Option<String>,
    project_id: Option<String>,
    request_id: Option<String>,
    newest_count: i32,
    daily_days: i32,
    confirmed_at: OffsetDateTime,
    answered_at: Option<OffsetDateTime>,
}

impl Confirmation {
    pub(super) fn rule(&self) -> Rule {
        Rule {
            newest_count: self.newest_count,
            daily_days: self.daily_days,
        }
    }
}

pub(super) async fn current(db: &mut PgConnection) -> Result<Option<Confirmation>, Error> {
    Ok(sqlx::query_as(
        "SELECT c.id,c.source,c.project_id::text,c.request_id::text,c.response_id::text,
                c.newest_count,c.daily_days,c.confirmed_at,c.answered_at
         FROM checklist.backup_retention_confirmations c
         JOIN checklist.installation i ON i.incarnation=c.incarnation
         JOIN checklist.owner_proofs p ON p.challenge_id=c.proof_id AND p.incarnation=i.incarnation
             AND p.action=c.proof_action AND p.signed_envelope->>'server_id'=i.server_id::text
         ORDER BY c.confirmed_at DESC,c.id DESC LIMIT 1",
    )
    .fetch_optional(db)
    .await?)
}

pub(super) async fn status(db: &mut PgConnection) -> Result<Value, Error> {
    let current = current(db).await?;
    let rule = current.as_ref().map_or(Rule::PROPOSED, Confirmation::rule);
    let pins: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.backup_generations WHERE pinned AND state<>'retired'",
    )
    .fetch_one(&mut *db)
    .await?;
    let (ready, leased): (bool, bool) = sqlx::query_as(
        "SELECT EXISTS(SELECT FROM checklist.worker_jobs WHERE kind=$1 AND state='ready'),
                EXISTS(SELECT FROM checklist.worker_jobs WHERE kind=$1 AND state='leased')",
    )
    .bind(RETENTION_JOB_KIND)
    .fetch_one(&mut *db)
    .await?;
    let history: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_strip_nulls(jsonb_build_object(
            'status',payload->'status','moved_count',payload->'moved_count','retained_count',payload->'retained_count',
            'error_code',payload->'error_code','posix_errno',payload->'posix_errno',
            'trigger_operation_id',payload->'trigger_operation_id','occurred_at',occurred_at))
         FROM checklist.events
         WHERE kind IN ('backup_pruned','backup_retention_deferred') AND project_id IS NULL
           AND payload->>'origin'='automatic_backup_retention'
         ORDER BY seq DESC LIMIT 20",
    ).fetch_all(db).await?;
    let last = history.first();
    Ok(json!({
        "newest_count": rule.newest_count, "daily_days": rule.daily_days, "daily_timezone": "UTC",
        "owner_confirmed": current.is_some(), "automatic_prune": current.is_some(), "pin_count": pins,
        "rule_source": current.as_ref().map(|c| if c.source == "owner_settings" { "authenticated_app" } else { "owner_answer" }),
        "confirmed_at": current.as_ref().map(|c| timestamp(c.confirmed_at)),
        "last_result":last,"last_error":last.and_then(|result| result.get("error_code")),
        "moved_count":last.and_then(|result| result.get("moved_count")),
        "retry_due":current.is_some() && ready,"prune_pending":current.is_some() && leased,"history":history,
    }))
}

pub(super) async fn set(
    db: &mut PgConnection,
    rule: Rule,
    owner: &VerifiedOwner,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    super::lock(db).await?;
    sqlx::query(
        "INSERT INTO checklist.backup_retention_confirmations(
            id,incarnation,source,proof_id,newest_count,daily_days,confirmed_at)
         SELECT $1,incarnation,'owner_settings',$2,$3,$4,clock_timestamp() FROM checklist.installation",
    ).bind(Uuid::new_v4()).bind(owner.proof_id()).bind(rule.newest_count).bind(rule.daily_days)
        .execute(&mut *db).await?;
    Ok(success(status(db).await?))
}

#[derive(sqlx::FromRow)]
struct Answer {
    task_id: Option<String>,
    form: Value,
    form_revision: i64,
    form_identity: Option<Value>,
    origin: String,
    payload: Value,
    response_revision: i64,
    request_state: String,
    proof: Option<Uuid>,
    created_at: OffsetDateTime,
    latest: Option<String>,
}

fn refused(reason: &str) -> TransactionWork<CommandOutcome> {
    let message = match reason {
        "answer_from_other_installation" => {
            "This answer has no owner proof for this installation. Ask the owner to answer a new request here."
        }
        "newer_rule_exists" => {
            "The owner confirmed a newer backup retention rule. Ask for a fresh answer before changing it."
        }
        _ => {
            "This response cannot confirm backup retention. Use the latest complete owner answer on the current form that states one rule."
        }
    };
    TransactionWork::new(CommandOutcome::Complete(Terminal::Failure {
        code: "BACKUP_RETENTION_ANSWER_REFUSED".into(),
        body: Some(ReceiptBody::Inline(
            json!({"message":message,"details":{"reason":reason}}),
        )),
    }))
}

pub(super) async fn apply(
    db: &mut PgConnection,
    project: &str,
    request: &str,
    response: &str,
    actor: &str,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    // Request edits and responses take the same request row lock.
    let found: Option<i64> = sqlx::query_scalar(
        "SELECT form_revision::bigint FROM checklist.human_requests
         WHERE project_id=$1 AND id=$2 FOR SHARE",
    )
    .bind(project)
    .bind(request)
    .fetch_optional(&mut *db)
    .await?;
    if found.is_none() {
        return Ok(refused("request_not_in_project"));
    }
    super::lock(db).await?;
    let answer: Option<Answer> = sqlx::query_as(
        "SELECT r.task_id::text,r.form,r.form_revision::bigint,r.details->'form_identity' AS form_identity,
                r.state AS request_state,a.payload,a.origin,a.form_revision::bigint AS response_revision,a.created_at,
                p.challenge_id AS proof,
                (SELECT z.id::text FROM checklist.request_responses z WHERE z.project_id=r.project_id
                 AND z.request_id=r.id AND z.payload @> '{\"complete\":true}'
                 ORDER BY z.created_at DESC,z.id DESC LIMIT 1) AS latest
         FROM checklist.human_requests r
         JOIN checklist.request_responses a ON (a.project_id,a.request_id)=(r.project_id,r.id)
         CROSS JOIN checklist.installation i
         LEFT JOIN checklist.owner_proofs p ON p.challenge_id=a.proof_id AND p.project_id=r.project_id
             AND p.action='human_request_answer' AND p.incarnation=i.incarnation
             AND p.signed_envelope->>'server_id'=i.server_id::text
         WHERE r.project_id=$1 AND r.id=$2 AND a.id=$3 FOR SHARE OF a",
    ).bind(project).bind(request).bind(response).fetch_optional(&mut *db).await?;
    let Some(answer) = answer else {
        return Ok(refused("response_not_on_request"));
    };
    if answer.origin == "legacy_other" {
        return Ok(refused("response_not_from_owner"));
    }
    let Some(proof) = answer.proof.filter(|_| answer.origin == "owner_verified") else {
        return Ok(refused("answer_from_other_installation"));
    };
    if answer.payload["complete"] != true
        || !matches!(answer.payload["action"].as_str(), Some("answered" | "send"))
        || answer.request_state != "answered"
    {
        return Ok(refused("answer_not_complete"));
    }
    if answer.form_revision != answer.response_revision
        || answer.form_identity.is_none()
        || answer.form_identity.as_ref() != answer.payload.get("form_identity")
    {
        return Ok(refused("answer_for_old_form"));
    }
    if answer.latest.as_deref() != Some(response) {
        return Ok(refused("answer_superseded"));
    }
    let rule = match stated_rule(&answer.form, &answer.payload) {
        Ok(rule) => rule,
        Err(reason) => return Ok(refused(reason)),
    };
    if let Some(current) = current(db).await? {
        if current.project_id.as_deref() == Some(project)
            && current.request_id.as_deref() == Some(request)
            && current.response_id.as_deref() == Some(response)
        {
            return Ok(success(summary(
                rule,
                request,
                response,
                &answer,
                current.confirmed_at,
                true,
            )));
        }
        if answer.created_at <= current.answered_at.unwrap_or(current.confirmed_at) {
            return Ok(refused("newer_rule_exists"));
        }
    }
    let confirmed_at: OffsetDateTime = sqlx::query_scalar(
        "INSERT INTO checklist.backup_retention_confirmations(
             id,incarnation,source,project_id,request_id,response_id,live_response_id,proof_id,
             newest_count,daily_days,answered_at,confirmed_at)
         SELECT $1,incarnation,'owner_answer',$2,$3,$4,$4,$5,$6,$7,$8,clock_timestamp() FROM checklist.installation
         RETURNING confirmed_at",
    ).bind(Uuid::new_v4()).bind(project).bind(request).bind(response).bind(proof)
        .bind(rule.newest_count).bind(rule.daily_days).bind(answer.created_at).fetch_one(db).await?;
    let result = summary(rule, request, response, &answer, confirmed_at, false);
    let mut work = success(result.clone());
    work.events.push(event(
        Some(project),
        answer.task_id.as_deref(),
        actor,
        "backup_retention_answer_applied",
        None,
        result,
    ));
    Ok(work)
}

fn stated_rule(form: &Value, response: &Value) -> Result<Rule, &'static str> {
    let mut rule = None;
    for answer in response["answers"].as_array().into_iter().flatten() {
        let Some(question) = form["questions"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|question| question["id"] == answer["question_id"])
        else {
            continue;
        };
        let labels = answer["option_ids"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|id| {
                question["options"]
                    .as_array()?
                    .iter()
                    .find(|option| option["id"] == *id)?["label"]
                    .as_str()
            });
        let text = answer["custom_text"]
            .as_str()
            .or_else(|| answer["text"].as_str());
        for next in labels.chain(text).filter_map(Rule::stated) {
            if rule.is_some_and(|previous| previous != next) {
                return Err("more_than_one_rule");
            }
            rule = Some(next);
        }
    }
    rule.ok_or("no_rule_in_answer")
}

fn timestamp(value: OffsetDateTime) -> String {
    value
        .format(&Rfc3339)
        .expect("database timestamp in RFC3339 range")
}

fn summary(
    rule: Rule,
    request: &str,
    response: &str,
    answer: &Answer,
    confirmed_at: OffsetDateTime,
    already_applied: bool,
) -> Value {
    json!({
        "status":"rule_confirmed_from_answer","newest_count":rule.newest_count,"daily_days":rule.daily_days,
        "daily_timezone":"UTC","rule_source":"owner_answer","request_id":request,"response_id":response,
        "answered_at":timestamp(answer.created_at),"confirmed_at":timestamp(confirmed_at),"already_applied":already_applied,
    })
}
