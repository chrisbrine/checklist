use super::{Page, epic_proof, opt_pg_text, pg_text, receipts::optional_time, split};
use crate::importer::{
    Error, Importer, Result,
    bundle::{Line, integer},
    digest_text,
};
use serde_json::{Value, json};
use sqlx::{PgConnection, Postgres, Transaction};

mod cold;
mod storage;
mod storage_history;

use cold::{cold, manifest, membership};

const ORDERED_FAMILIES: &[&str] = &[
    "project",
    "status",
    "tag",
    "group",
    "session",
    "task",
    "conversation",
    "attempt",
    "manifest",
    "review_request",
    "review",
    "finding",
    "triage_membership_exit",
    "triage_membership_interval",
    "batch",
    "import_receipt",
    "import_record",
    "attachment",
    "message",
    "request",
    "delivery",
    "relation",
    "policy_revision",
    "project_context_revision",
    "taxonomy_revision",
];

impl Importer {
    pub(super) async fn project_records(&self, tx: &mut Transaction<'_, Postgres>) -> Result<()> {
        self.prepare_memberships(tx).await?;
        sqlx::raw_sql(include_str!("sql/generations.sql"))
            .execute(&mut **tx)
            .await?;
        for &family in ORDERED_FAMILIES {
            self.project_family(tx, family).await?;
        }
        // Group payloads can reference Epics that sort after the source group.
        let mut groups = Page::new("records/records--group.ndjson");
        while let Some(rows) = groups.next(tx).await? {
            for line in rows {
                let record = Record::new(&line)?;
                epic_proof(tx, "record", record.id, record.project, &line, record.body).await?;
            }
        }
        for family in self.bundle.families.iter().filter(|f| f.table == "records") {
            if !ORDERED_FAMILIES.contains(&family.label.as_str())
                && !matches!(
                    family.label.as_str(),
                    "storage_job" | "storage_hold" | "cleanup_job" | "cleanup_preview"
                )
            {
                self.project_family(tx, &family.label).await?;
            }
        }
        self.verify_graph(tx).await?;
        Ok(())
    }

    async fn project_family(&self, db: &mut PgConnection, family: &str) -> Result<()> {
        let mut page = Page::new(format!("records/records--{family}.ndjson"));
        while let Some(rows) = page.next(db).await? {
            for line in rows {
                let record = Record::new(&line)?;
                project_family_record(db, family, &record).await?;
                project_legacy_references(db, family, &line, &record).await?;
            }
        }
        Ok(())
    }

    async fn verify_graph(&self, db: &mut PgConnection) -> Result<()> {
        let bad_edges: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                SELECT FROM checklist.relations r JOIN checklist.tickets t ON t.id=r.target_task_id
                WHERE r.state='active' AND t.project_id<>r.project_id AND NOT EXISTS (
                    SELECT FROM checklist.tickets own WHERE own.project_id=r.project_id AND own.id=r.target_task_id
                )
             )",
        ).fetch_one(&mut *db).await?;
        if bad_edges {
            return Err(Error::Conflict("cross-project relation"));
        }
        let cycles: bool = sqlx::query_scalar(
            "WITH RECURSIVE edges(project,source,target) AS (
               SELECT project_id,source_task_id,target_task_id FROM checklist.relations
               WHERE state='active' AND relation='prerequisite' AND required
             ), walk(project,source,target) AS (
               SELECT project,source,target FROM edges
               UNION
               SELECT walk.project,walk.source,edges.target FROM walk
               JOIN edges ON edges.project=walk.project AND edges.source=walk.target
             ) SELECT EXISTS (SELECT FROM walk WHERE source=target)",
        )
        .fetch_one(&mut *db)
        .await?;
        if cycles {
            return Err(Error::Conflict("required prerequisite cycle"));
        }
        Ok(())
    }
}

async fn project_legacy_references(
    db: &mut PgConnection,
    family: &str,
    line: &Line,
    record: &Record<'_>,
) -> Result<()> {
    if family == "group" {
        return Ok(());
    }
    epic_proof(db, "record", record.id, record.project, line, record.body).await
}

async fn project_family_record(
    db: &mut PgConnection,
    family: &str,
    record: &Record<'_>,
) -> Result<()> {
    match family {
        "project"
        | "status"
        | "tag"
        | "group"
        | "task"
        | "relation"
        | "attempt"
        | "conversation"
        | "message"
        | "attachment"
        | "policy_revision"
        | "project_context_revision"
        | "taxonomy_revision" => typed(db, family, record).await?,
        "session" => session(db, record).await?,
        "delivery" => delivery(db, record).await?,
        "request" => request(db, record).await?,
        "profile" => profile(db, record).await?,
        "manifest" => manifest(db, record).await?,
        "triage_membership_exit" => {}
        "triage_membership_interval" => membership(db, record).await?,
        "review_request"
        | "review"
        | "finding"
        | "batch"
        | "import_record"
        | "direction_disposition"
        | "handoff"
        | "recipient_target" => cold(db, family, record).await?,
        "batch_claim"
        | "batch_disposition"
        | "checkpoint"
        | "delegation"
        | "finding_resolution"
        | "import_receipt"
        | "native_closure"
        | "ordinary_mention_plan"
        | "policy_proposal"
        | "source_capture"
        | "source_execution"
        | "task_alias"
        | "task_session" => workflow(db, family, record).await?,
        name if name.starts_with("media_") => media(db, name, record).await?,
        _ => {
            return Err(Error::Unproved(
                "source business family needs a destination mapping",
            ));
        }
    }
    Ok(())
}

struct Record<'a> {
    id: &'a str,
    project: Option<&'a str>,
    revision: i64,
    ordinal: Option<i64>,
    body: &'a Value,
}

impl<'a> Record<'a> {
    fn new(line: &'a Line) -> Result<Self> {
        Ok(Self {
            id: pg_text(&line.key[0])?,
            project: opt_pg_text(&line.body["project_id"])?,
            revision: integer(&line.revision)?,
            ordinal: line.ordinal()?,
            body: &line.body["data"],
        })
    }
}

// The SQL files keep the target columns, conversion and constraints visible
// next to the mapped Swift fields. Each statement takes one verified record.
async fn typed(db: &mut PgConnection, family: &str, source: &Record<'_>) -> Result<()> {
    let sql = match family {
        "project" => include_str!("sql/project.sql"),
        "status" => include_str!("sql/status.sql"),
        "tag" => include_str!("sql/tag.sql"),
        "group" => include_str!("sql/group.sql"),
        "task" => include_str!("sql/task.sql"),
        "attempt" => include_str!("sql/attempt.sql"),
        "conversation" => include_str!("sql/conversation.sql"),
        "message" => include_str!("sql/message.sql"),
        "attachment" => include_str!("sql/attachment.sql"),
        "relation" => include_str!("sql/relation.sql"),
        "policy_revision" | "project_context_revision" | "taxonomy_revision" => {
            include_str!("sql/project_revision.sql")
        }
        _ => unreachable!("closed list of typed mappings"),
    };
    let query = sqlx::query(sql)
        .bind(source.id)
        .bind(source.project)
        .bind(source.revision)
        .bind(source.ordinal)
        .bind(source.body)
        .bind(family);
    let changed = if matches!(family, "group" | "task" | "attempt" | "conversation") {
        query.fetch_optional(&mut *db).await?.is_some()
    } else {
        query.execute(&mut *db).await?.rows_affected() != 0
    };
    if !changed {
        return Err(Error::Unproved(
            "record does not meet the typed destination mapping",
        ));
    }
    Ok(())
}

async fn session(db: &mut PgConnection, record: &Record<'_>) -> Result<()> {
    let body = record.body;
    let provider = pg_text(&body["provider"])?;
    let installation = opt_pg_text(&body["installation"])?;
    let conversation = opt_pg_text(&body["native_conversation_id"])?;
    let subagent = opt_pg_text(&body["native_subagent_id"])?;
    let seen = optional_time(&body["last_seen"])?;
    let ended = optional_time(&body["ended_at"])?;
    // Generation 1 means unknown history. Reserve every distinct observed
    // generation below the fenced destination session's next authority.
    let frontier: i64 = sqlx::query_scalar(
        "SELECT coalesce(max(mapped),1) FROM pg_temp.move_generations WHERE session=$1",
    )
    .bind(record.id)
    .fetch_one(&mut *db)
    .await?;
    let mut details = body.clone();
    details["legacy_authorization_frontier"] = json!(frontier);
    sqlx::query(
        "INSERT INTO checklist.sessions (id,revision,provider,native_installation,native_conversation_id,
             native_subagent_id,authorization_generation,state,last_seen,ended_at,details)
         VALUES ($1,$2,$3,$4,$5,$6,$7,'fenced',$8,$9,$10)",
    ).bind(record.id).bind(record.revision).bind(provider).bind(installation).bind(conversation)
        .bind(subagent).bind(frontier).bind(seen).bind(ended).bind(&details).execute(&mut *db).await?;
    let projects = if let Some(projects) = body["project_ids"].as_array() {
        projects.iter().map(pg_text).collect::<Result<Vec<_>>>()?
    } else {
        record.project.into_iter().collect()
    };
    for (index, project) in projects.into_iter().enumerate() {
        sqlx::query(
            "INSERT INTO checklist.session_projects (project_id,session_id,generation,status,inbox_ordinal)
             VALUES ($1,$2,$4,'fenced',$3)",
        ).bind(project).bind(record.id).bind(index as i32).bind(frontier).execute(&mut *db).await?;
    }
    Ok(())
}

async fn delivery(db: &mut PgConnection, record: &Record<'_>) -> Result<()> {
    let body = record.body;
    let state = pg_text(&body["state"])?;
    let acknowledgment = optional_time(&body["acknowledged_at"])?;
    let verdict = match (state, body["external_outcome"].as_str()) {
        ("acknowledged", _) if acknowledgment.is_some() => "acknowledged",
        (_, Some("delivered"))
            if !body["provider_effect_id"].is_null() || !body["delivered_at"].is_null() =>
        {
            "delivered"
        }
        (_, Some("definitively_refused")) if body["definitive_no_effect"] == true => {
            "definitively_refused"
        }
        (_, Some("never_dispatched")) if body["dispatch_admitted"] == false => "never_dispatched",
        // A queued note without a dispatch proof is not redriven. Missing or
        // contradictory evidence never upgrades it to a terminal outcome.
        _ => "unknown",
    };
    sqlx::query(
        "INSERT INTO checklist.deliveries (project_id,id,revision,storage_order,message_id,recipient_session_id,
            recipient_generation,recipient_attempt_id,recipient_role,state,push_state,hook_state,created_at,
            updated_at,acknowledged_at,external_outcome,provider_effect_id,deduplication_ref,details)
         SELECT $1,$2,$3,$4,$5,$6,
             coalesce((SELECT mapped FROM pg_temp.move_generations
                 WHERE session=$6 AND source=$17->>'recipient_authorization_generation'),1),
             $7,$8,'quarantined',$9,$10,$11,$12,$13,$14,$15,$16,$17
         WHERE EXISTS (SELECT FROM checklist.messages WHERE project_id=$1 AND id=$5)
           AND EXISTS (SELECT FROM checklist.session_projects WHERE project_id=$1 AND session_id=$6)",
    ).bind(record.project).bind(record.id).bind(record.revision).bind(record.ordinal)
        .bind(pg_text(&body["message_id"])?).bind(pg_text(&body["recipient_session_id"])?)
        .bind(opt_pg_text(&body["recipient_attempt_id"])?).bind(opt_pg_text(&body["recipient_role"])?)
        .bind(opt_pg_text(&body["push_state"])?).bind(opt_pg_text(&body["hook_state"])?)
        .bind(optional_time(&body["created_at"])?).bind(optional_time(&body["updated_at"])?)
        .bind(acknowledgment).bind(verdict)
        .bind(opt_pg_text(&body["provider_effect_id"])?).bind(opt_pg_text(&body["deduplication_ref"])?)
        .bind(body).execute(&mut *db).await?
        .rows_affected().eq(&1).then_some(()).ok_or(Error::Unproved("scoped delivery parent"))
}

async fn request(db: &mut PgConnection, record: &Record<'_>) -> Result<()> {
    let body = record.body;
    let label = pg_text(&body["requester"])?;
    let source_session = opt_pg_text(&body["requester_session_id"])?;
    let (kind, session, generation) = match (label, source_session) {
        ("human_ui" | "owner", _) | (_, Some("human")) => ("owner", None, None),
        ("system" | "service", _) | (_, Some("system")) => ("system", None, None),
        (_, Some(session)) => {
            let generation: Option<i64> = sqlx::query_scalar(
                "SELECT mapped FROM pg_temp.move_generations g JOIN checklist.sessions s ON s.id=g.session
                 WHERE g.session=$1 AND g.source=$2",
            ).bind(session).bind(opt_pg_text(&body["requester_authorization_generation"])?)
                .fetch_optional(&mut *db).await?;
            if let Some(generation) = generation {
                ("worker", Some(session), Some(generation))
            } else {
                ("historical", None, None)
            }
        }
        _ => ("historical", None, None),
    };
    let default_form =
        json!({"questions": body["questions"], "file_requests": body["file_requests"]});
    let form = body.get("form").unwrap_or(&default_form);
    let target = opt_pg_text(&body["target_sha256"])?
        .or(opt_pg_text(&body["target_digest"])?)
        .map(digest_text)
        .transpose()?;
    sqlx::query(
        "INSERT INTO checklist.human_requests (project_id,id,revision,storage_order,task_id,requester_kind,
            requester_label,form_revision,target_attachment_id,target_manifest_id,target_digest,
            blocking,state,owner_snoozed,created_at,updated_at,form,details,requester_session_id,requester_generation)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20)",
    ).bind(record.project).bind(record.id).bind(record.revision).bind(record.ordinal)
        .bind(opt_pg_text(&body["task_id"])?).bind(kind).bind(label)
        .bind(body["form_revision"].as_i64().unwrap_or(1))
        .bind(opt_pg_text(&body["target_attachment_id"])?).bind(opt_pg_text(&body["target_manifest_id"])?)
        .bind(target.as_ref().map(|v| &v[..])).bind(body["blocking"].as_bool().unwrap_or(false))
        .bind(body["state"].as_str().unwrap_or("")).bind(body["owner_snoozed"].as_bool().unwrap_or(false))
        .bind(optional_time(&body["created_at"])?).bind(optional_time(&body["updated_at"])?)
        .bind(form).bind(body).bind(session).bind(generation).execute(&mut *db).await?;
    for response in body["responses"].as_array().into_iter().flatten() {
        let origin = match response["origin"].as_str() {
            Some("human_ui" | "owner_verified" | "legacy_human") => "legacy_human",
            _ => "legacy_other",
        };
        sqlx::query(
            "INSERT INTO checklist.request_responses (project_id,id,request_id,revision,form_revision,origin,created_at,payload)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8)",
        ).bind(record.project).bind(pg_text(&response["id"])?).bind(record.id)
            .bind(response["revision"].as_i64().unwrap_or(1))
            .bind(response["form_revision"].as_i64().unwrap_or(1))
            .bind(origin).bind(optional_time(&response["created_at"])?).bind(response)
            .execute(&mut *db).await?;
    }
    Ok(())
}

async fn profile(db: &mut PgConnection, record: &Record<'_>) -> Result<()> {
    let (inline, payload) = split(db, record.body).await?;
    sqlx::query(
        "INSERT INTO checklist.internal_receipts (id, family, revision, details, payload_id)
         VALUES ($1,'legacy_profile',$2,COALESCE($3,'{}'::jsonb),$4)",
    )
    .bind(record.id)
    .bind(record.revision)
    .bind(inline)
    .bind(payload)
    .execute(db)
    .await?;
    Ok(())
}

async fn workflow(db: &mut PgConnection, family: &str, record: &Record<'_>) -> Result<()> {
    let body = record.body;
    let parent_field = match family {
        "batch_claim" | "batch_disposition" => "batch_id",
        "checkpoint" | "delegation" | "handoff" | "source_capture" | "source_execution" => {
            "attempt_id"
        }
        "finding_resolution" => "finding_id",
        "native_closure" | "task_session" => "session_id",
        _ => "parent_id",
    };
    let at = optional_time(&body["created_at"])?
        .or(optional_time(&body["observed_at"])?)
        .or(optional_time(&body["captured_at"])?);
    let state = match family {
        "ordinary_mention_plan" => Some("expired"),
        "handoff" | "delegation" if body["state"] == "offered" => Some("fenced"),
        _ => body["state"].as_str().or(body["disposition"].as_str()),
    };
    let (inline, payload) = split(db, body).await?;
    sqlx::query(
        "INSERT INTO checklist.workflow_records (id,project_id,task_id,family,revision,parent_id,
            state,actor,created_at,details,payload_id)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,COALESCE($10,'{}'::jsonb),$11)",
    )
    .bind(record.id)
    .bind(record.project)
    .bind(opt_pg_text(&body["task_id"])?)
    .bind(family)
    .bind(record.revision)
    .bind(opt_pg_text(&body[parent_field])?)
    .bind(state)
    .bind(opt_pg_text(&body["actor"])?.or(opt_pg_text(&body["principal"])?))
    .bind(at)
    .bind(inline)
    .bind(payload)
    .execute(db)
    .await?;
    Ok(())
}

async fn media(db: &mut PgConnection, family: &str, record: &Record<'_>) -> Result<()> {
    let body = record.body;
    let origin = match body["origin"].as_str() {
        Some("owner_verified" | "human_ui") => Some("legacy_human"),
        other => other,
    };
    let (inline, payload) = split(db, body).await?;
    sqlx::query(
        "INSERT INTO checklist.media_records (id,project_id,revision,family,type_id,round_id,item_id,task_id,
            state,origin,authored_at,details,payload_id)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,COALESCE($12,'{}'::jsonb),$13)",
    ).bind(record.id).bind(record.project).bind(record.revision).bind(family)
        .bind(opt_pg_text(&body["type_id"])?).bind(opt_pg_text(&body["round_id"])?)
        .bind(opt_pg_text(&body["item_id"])?).bind(opt_pg_text(&body["task_id"])?)
        .bind(body["state"].as_str()).bind(origin).bind(optional_time(&body["created_at"])?)
        .bind(inline).bind(payload).execute(db).await?;
    Ok(())
}
