//! Tickets, prerequisites, and scoped read projections.

mod bulk;
mod page;
mod relations;

pub(crate) use page::{open_page, page, seal_page};
pub(crate) use relations::{prerequisites, relation_list};

use crate::{
    Error,
    events::EventDraft,
    projects::{Actor, CommandResult, Fault, epics, id, new_id, revision, string},
};
use checklist_domain::tickets::{action_category, closing, pickup_eligible, protected_transition};
use serde_json::{Value, json};
use sqlx::PgConnection;

macro_rules! sql_ticket_select { () => { "SELECT t.details || jsonb_strip_nulls(jsonb_build_object(
    'id',t.id,'project_id',t.project_id,'key',t.key,'epic_id',t.epic_id,'status_id',t.status_id,'title',t.title,
    'brief',t.brief,'kind',t.kind,'readiness',t.readiness,'priority',t.priority,'order',t.sort_order,
    'revision',t.revision,'archived',t.archived,'trashed',t.trashed,'created_at',t.created_at,
    'updated_at',t.updated_at,'active_attempt_id',t.active_attempt_id,'current_manifest_id',t.current_manifest_id,
    'status_name',s.name,'status_category',s.category,'status',s.name))
    || CASE WHEN t.purged THEN '{\"purged\":true}'::jsonb ELSE '{}'::jsonb END
    FROM checklist.tickets t LEFT JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id" }; }

pub(crate) async fn raw(db: &mut PgConnection, p: &str, task: &str) -> Result<Value, Error> {
    sqlx::query_scalar(concat!(
        sql_ticket_select!(),
        " WHERE t.project_id=$1 AND t.id=$2"
    ))
    .bind(p)
    .bind(task)
    .fetch_optional(db)
    .await?
    .ok_or(Error::NotFound)
}

pub(crate) async fn get(db: &mut PgConnection, p: &str, id_or_key: &str) -> Result<Value, Error> {
    let task = task_ref(db, p, id_or_key).await?;
    projection(db, p, task).await
}

pub(crate) async fn task_ref(
    db: &mut PgConnection,
    p: &str,
    id_or_key: &str,
) -> Result<Value, Error> {
    if !checklist_domain::identity::identifier_valid(id_or_key) {
        return Err(Error::InvalidInput);
    }
    let mut rows: Vec<Value> = sqlx::query_scalar(concat!(
        sql_ticket_select!(),
        " WHERE t.project_id=$1
        AND (t.id=$2 OR t.key=$2) ORDER BY (t.id=$2) DESC LIMIT 2"
    ))
    .bind(p)
    .bind(id_or_key)
    .fetch_all(db)
    .await?;
    if rows.len() > 1 && rows[0]["id"] != id_or_key {
        return Err(Error::Conflict);
    }
    if rows.is_empty() {
        return Err(Error::NotFound);
    }
    Ok(rows.remove(0))
}

pub(crate) fn queue_eligible(task: &Value) -> bool {
    task["disposition"] != "superseded"
        && task["archived"] != true
        && task["trashed"] != true
        && task["purged"] != true
        && !has_work(task)
}

fn has_work(task: &Value) -> bool {
    !task["active_attempt_id"].is_null() || task.get("active_verification_request_id").is_some()
}

async fn retirement_safe(db: &mut PgConnection, p: &str, task: &Value) -> Result<(), Fault> {
    let id = task["id"].as_str().ok_or(Error::Conflict)?;
    let found: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM checklist.attempts
        WHERE project_id=$1 AND task_id=$2 AND state='active') OR EXISTS(SELECT 1 FROM checklist.review_requests
        WHERE project_id=$1 AND task_id=$2 AND state IN ('claimed','active','human_pending'))")
        .bind(p).bind(id).fetch_one(&mut *db).await?;
    if found || has_work(task) {
        return Err(Fault::code("CLAIM_CONFLICT"));
    }
    if task["purged"] == true {
        return Err(Fault::code("NOT_FOUND"));
    }
    let source_active: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.workflow_records
         WHERE (project_id=$1 OR project_id IS NULL) AND family='source_execution'
           AND COALESCE(task_id,details->>'task_id')=$2
           AND (COALESCE(state,details->>'state') IN ('queued','running','interrupted')
                OR details->'process_stop_unverified'='true'::jsonb))",
    )
    .bind(p)
    .bind(id)
    .fetch_one(db)
    .await?;
    if source_active {
        return Err(Fault::code("SOURCE_EXECUTION_ACTIVE"));
    }
    Ok(())
}

pub(crate) async fn projection(
    db: &mut PgConnection,
    p: &str,
    mut task: Value,
) -> Result<Value, Error> {
    let id = task["id"].as_str().ok_or(Error::Conflict)?.to_owned();
    let tags: Vec<Value> = sqlx::query_scalar(
        "SELECT to_jsonb(g)-'storage_order' FROM checklist.ticket_tags link
        JOIN checklist.tags g ON g.project_id=link.project_id AND g.id=link.tag_id
        WHERE link.project_id=$1 AND link.ticket_id=$2 ORDER BY g.storage_order LIMIT 1001",
    )
    .bind(p)
    .bind(&id)
    .fetch_all(&mut *db)
    .await?;
    if tags.len() > 1000 {
        return Err(Error::Conflict);
    }
    if task.get("tag_ids").is_none() {
        task["tag_ids"] = json!(tags.iter().map(|tag| &tag["id"]).collect::<Vec<_>>());
    }
    let prerequisites = prerequisites(db, p, &id).await?;
    let blockers: Vec<_> = prerequisites
        .iter()
        .filter(|edge| edge["required"] == true && edge["satisfied"] != true)
        .cloned()
        .collect();
    let blocked = !blockers.is_empty();
    let queue = queue_eligible(&task);
    let ready = task["readiness"].as_str().unwrap_or("draft");
    let category = task["status_category"].as_str().unwrap_or("unknown");
    let pickup = pickup_eligible(queue, ready, category, blocked);
    let effective = if ready == "ready" && blocked {
        "blocked"
    } else {
        ready
    }
    .to_owned();
    let active = !task["active_attempt_id"].is_null() || category=="active" ||
        sqlx::query_scalar::<_,bool>("SELECT EXISTS(
            SELECT 1 FROM checklist.triage_memberships m JOIN checklist.triages g ON g.project_id=m.project_id AND g.id=m.triage_id
            WHERE m.project_id=$1 AND m.task_id=$2 AND m.exited_at IS NULL AND NOT g.archived AND (
                EXISTS(SELECT 1 FROM checklist.triage_orchestrations o WHERE o.project_id=g.project_id
                    AND o.triage_id=g.id AND o.ended_at IS NULL AND o.state='active')
                OR EXISTS(SELECT 1 FROM checklist.triage_memberships n JOIN checklist.tickets t
                    ON t.project_id=n.project_id AND t.id=n.task_id LEFT JOIN checklist.statuses s
                    ON s.project_id=t.project_id AND s.id=t.status_id WHERE n.project_id=g.project_id
                    AND n.triage_id=g.id AND n.exited_at IS NULL AND (t.active_attempt_id IS NOT NULL OR s.category='active'))))")
            .bind(p).bind(&id).fetch_one(&mut *db).await?;
    let canonical = relations::canonical(db, p, &id, &task).await?;
    task["needs_epic"] =
        json!(task["purged"] != true && task["epic_id"].as_str().is_none_or(str::is_empty));
    task["active_attention"] = json!(active);
    task["queue_eligible"] = json!(queue);
    task["pickup_eligible"] = json!(pickup);
    task["effective_readiness"] = json!(effective);
    task["body"] = task["brief"].clone();
    if let Some(plan) = task.get("planned_assignee") {
        task["assignee"] = plan.clone();
    }
    task["tags"] = json!(tags);
    task["prerequisite_ids"] = json!(
        prerequisites
            .iter()
            .filter_map(|edge| edge["task_id"].as_str())
            .collect::<Vec<_>>()
    );
    task["required_prerequisite_ids"] = json!(
        prerequisites
            .iter()
            .filter(|edge| edge["required"] == true)
            .filter_map(|edge| edge["task_id"].as_str())
            .collect::<Vec<_>>()
    );
    task["prerequisites_satisfied"] = json!(!blocked);
    if blocked {
        task["blocked_reason"] = json!(
            blockers
                .iter()
                .filter_map(|row| row["reason"].as_str())
                .collect::<Vec<_>>()
                .join(" ")
        );
    }
    task["prerequisites"] = json!(prerequisites);
    task["prerequisite_blockers"] = json!(blockers);
    task["canonical_task_id"] = json!(canonical);
    if let Some(reason) = status_reason(db, p, &id, &task).await? {
        task["status_reason"] = reason;
    }
    Ok(task)
}

async fn status_reason(
    db: &mut PgConnection,
    p: &str,
    task: &str,
    value: &Value,
) -> Result<Option<Value>, Error> {
    // Only the latest status boundary can supply a current explanation.
    Ok(sqlx::query_scalar("SELECT jsonb_build_object('text',e.payload->>'reason','actor',e.actor,
        'actor_display',COALESCE(e.payload->>'actor_display',CASE WHEN e.owner_proof_id IS NOT NULL THEN 'You' ELSE 'Agent' END),
        'at',e.occurred_at)
        FROM (SELECT actor,kind,occurred_at,payload,owner_proof_id FROM checklist.events
          WHERE project_id=$1 AND entity_id=$2 AND kind IN (
            'task_transitioned','status_changed','status_remapped','work_claimed','work_released',
            'work_submitted','claim_revoked','work_released_native_closure','review_requested',
            'review_reject','human_approval_reject','task_completed') ORDER BY seq DESC LIMIT 1) e
        WHERE length(btrim(e.payload->>'reason'))>0
          AND (CASE WHEN e.payload ? 'to_status_id' THEN e.payload->>'to_status_id'=$3
                    WHEN e.kind='work_released' THEN $4 IN ('queued','review') ELSE true END)")
        .bind(p).bind(task).bind(value["status_id"].as_str()).bind(value["status_category"].as_str())
        .fetch_optional(db).await?)
}

pub(crate) async fn write(
    db: &mut PgConnection,
    p: &str,
    method: &str,
    args: &Value,
    actor: &Actor,
    events: &mut Vec<EventDraft>,
) -> CommandResult {
    match method {
        "task_edit" | "task_transition" | "task_archive" => {
            let task = command_task(db, p, args).await?;
            let id = task["id"].as_str().ok_or(Error::Conflict)?;
            match method {
                "task_edit" => edit(db, p, &task, args, actor, events).await?,
                "task_transition" => transition(db, p, &task, args, actor, events).await?,
                _ => archive(db, p, &task, args, actor, events).await?,
            };
            let mut result = get(db, p, id).await?;
            if method == "task_transition" {
                // The new event is finalized after materializing the reply.
                let event = events.last().ok_or(Error::Conflict)?;
                result
                    .as_object_mut()
                    .ok_or(Error::Conflict)?
                    .remove("status_reason");
                if let Some(reason) = event.payload["reason"]
                    .as_str()
                    .filter(|r| !r.trim().is_empty())
                {
                    result["status_reason"] = json!({"text":reason,"actor":actor.principal,
                        "actor_display":event.payload["actor_display"],"at":result["updated_at"]});
                }
            } else if method == "task_archive"
                && matches!(
                    args["action"].as_str().unwrap_or("archive"),
                    "archive" | "unarchive"
                )
            {
                result["cleaned_original_count"] = json!(cleaned_originals(db, p, id).await?);
            }
            Ok(result)
        }
        "task_create" => create(db, p, args, actor, events).await,
        "task_link" => relations::link(db, p, args, actor, events).await,
        "relation_import" => relations::import(db, p, args, actor, events).await,
        "task_bulk_edit" | "task_bulk_undo" => {
            bulk::apply(db, p, method, args, actor, events).await
        }
        _ => Err(Fault::code("INVALID_INPUT")),
    }
}

async fn create(
    db: &mut PgConnection,
    p: &str,
    args: &Value,
    actor: &Actor,
    events: &mut Vec<EventDraft>,
) -> CommandResult {
    let title = string(&args["title"], 2000, false)?;
    let brief = args
        .get("brief")
        .map(|v| string(v, 65536, true))
        .transpose()?
        .unwrap_or_default();
    let kind = args["kind"].as_str().unwrap_or("work");
    validate_kind(kind)?;
    let priority = args["priority"].as_str().unwrap_or("normal");
    validate_priority(priority)?;
    let status = status_for(db, p, "queued").await?;
    let epic = match id(&args["epic_id"]) {
        Ok(epic) => epic,
        Err(_) => {
            let epics: Vec<Value> = sqlx::query_scalar("SELECT jsonb_build_object('id',id,'key',key,'name',name)
                FROM checklist.epics WHERE project_id=$1 AND NOT archived ORDER BY storage_order LIMIT 200")
                .bind(p).fetch_all(&mut *db).await?;
            return Err(Fault::Rule("EPIC_REQUIRED", json!({"epics":epics})));
        }
    };
    let archived: bool =
        sqlx::query_scalar("SELECT archived FROM checklist.epics WHERE project_id=$1 AND id=$2")
            .bind(p)
            .bind(epic)
            .fetch_optional(&mut *db)
            .await?
            .ok_or(Error::NotFound)?;
    if archived || args.get("triage_id").is_some() {
        return Err(Fault::code("INVALID_INPUT"));
    }

    let (prefix, number): (String, i64) =
        sqlx::query_as("SELECT key_prefix,next_ticket_number FROM checklist.projects WHERE id=$1")
            .bind(p)
            .fetch_one(&mut *db)
            .await?;
    let key = args
        .get("key")
        .map(|value| string(value, 512, false).map(str::to_owned))
        .transpose()?
        .unwrap_or_else(|| format!("{prefix}-{number}"));
    let number = number.checked_add(1).ok_or(Error::Conflict)?;
    if sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM checklist.tickets WHERE project_id=$1 AND key=$2)",
    )
    .bind(p)
    .bind(&key)
    .fetch_one(&mut *db)
    .await?
    {
        return Err(Fault::code("KEY_CONFLICT"));
    }
    let task = new_id();
    let tags = validate_tags(db, p, args.get("tag_ids")).await?;
    let (owner, assignee) = assignment(db, p, kind, args.get("planned_assignee")).await?;
    let mut details = json!({"created_by":actor.principal,"origin":actor.origin(),"tag_ids":tags,
        "acceptance_revision":1,"acceptance":args.get("acceptance").cloned().unwrap_or_else(||json!([]))});
    let provenance = assignment_provenance(
        db,
        p,
        args.get("planned_assignee"),
        args.get("assignment_reason"),
        actor,
    )
    .await?;
    if let Some((reason, value)) = provenance {
        details["assignment_reason"] = json!(reason);
        details["assignment_provenance"] = value;
    }
    if let Some(value) = args.get("planned_assignee") {
        details["planned_assignee"] = value.clone();
    }
    if let Some(fields) = starter_fields(args.get("starter_fields"), kind)? {
        details["starter_fields"] = fields;
    }
    sqlx::query("INSERT INTO checklist.tickets
        (project_id,id,key,revision,epic_id,status_id,title,brief,kind,readiness,priority,assigned_owner,assigned_session_id,details,created_at,updated_at)
        VALUES ($1,$2,$3,1,$4,$5,$6,$7,$8,'draft',$9,$10,$11,$12,statement_timestamp(),statement_timestamp())")
        .bind(p).bind(&task).bind(&key).bind(epic).bind(status["id"].as_str()).bind(title).bind(brief)
        .bind(kind).bind(priority).bind(owner).bind(assignee).bind(details).execute(&mut *db).await?;
    replace_tags(db, p, &task, &tags).await?;
    sqlx::query("UPDATE checklist.projects SET next_ticket_number=$2 WHERE id=$1")
        .bind(p)
        .bind(number)
        .execute(&mut *db)
        .await?;
    epics::record_membership(db, p, epic).await?;
    events.push(actor.event(p, &task, "task", "task_created", 1, json!({"key":key})));
    let mut data = get(db, p, &task).await?;
    data["triage_membership"] = json!({"state":"none","text":format!("{} is in no Triage.", data["key"].as_str().ok_or(Error::Conflict)?)});
    Ok(data)
}

fn starter_limits(kind: &str) -> &'static [(&'static str, usize)] {
    match kind {
        "bug" => &[
            ("reproduction", 16_000),
            ("expected", 4000),
            ("actual", 4000),
        ],
        "playtest" => &[("build", 500), ("platform", 200), ("clip", 2000)],
        _ => &[],
    }
}

fn starter_fields(value: Option<&Value>, kind: &str) -> Result<Option<Value>, Fault> {
    let Some(value) = value.filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let fields = value.as_object().ok_or(Error::InvalidInput)?;
    let mut kept = serde_json::Map::new();
    for (key, value) in fields {
        let limit = starter_limits(kind)
            .iter()
            .find_map(|(field, limit)| (*field == key).then_some(*limit))
            .ok_or(Error::InvalidInput)?;
        let text = string(value, limit, true)?;
        if !text.trim().is_empty() {
            kept.insert(key.clone(), value.clone());
        }
    }
    Ok((!kept.is_empty()).then_some(Value::Object(kept)))
}

fn validate_kind(value: &str) -> Result<(), Fault> {
    if !matches!(value, "work" | "bug" | "asset" | "playtest" | "question") {
        return Err(Fault::code("INVALID_INPUT"));
    }
    Ok(())
}

fn validate_priority(value: &str) -> Result<(), Fault> {
    if !matches!(value, "urgent" | "high" | "normal" | "low" | "none") {
        return Err(Fault::code("INVALID_INPUT"));
    }
    Ok(())
}

async fn assignment<'a>(
    db: &mut PgConnection,
    p: &str,
    task_kind: &str,
    assignment: Option<&'a Value>,
) -> Result<(bool, Option<&'a str>), Fault> {
    let Some(value) = assignment else {
        return Ok((false, None));
    };
    let kind = value
        .as_str()
        .or(value["kind"].as_str())
        .ok_or_else(|| Fault::code("INVALID_INPUT"))?;
    let session = value.get("session_id").map(id).transpose()?;
    match kind {
        "human" if session.is_none() => Ok((true, None)),
        "unassigned" if session.is_none() => Ok((false, None)),
        "agent" if value.is_object() => {
            if value["access_mode"] == "observer_messenger" {
                return Err(Fault::code("FORBIDDEN"));
            }
            if value.as_object().is_some_and(|fields| {
                fields
                    .keys()
                    .any(|key| !matches!(key.as_str(), "kind" | "provider" | "session_id"))
            }) {
                return Err(Fault::code("INVALID_INPUT"));
            }
            let declared = value
                .get("provider")
                .map(|v| string(v, 100, false))
                .transpose()?;
            let recorded = if let Some(session) = session {
                let scoped: Option<String> = sqlx::query_scalar("SELECT s.provider FROM checklist.session_projects m
                    JOIN checklist.sessions s ON s.id=m.session_id WHERE m.project_id=$1 AND m.session_id=$2
                        AND COALESCE(s.details->>'role','worker')='worker' AND s.state NOT IN ('revoked','ended')
                        AND s.ended_at IS NULL")
                    .bind(p).bind(session).fetch_optional(&mut *db).await?;
                Some(scoped.ok_or_else(|| Fault::code("FORBIDDEN"))?)
            } else {
                None
            };
            if declared
                .zip(recorded.as_deref())
                .is_some_and(|(entered, actual)| entered != actual)
            {
                return Err(Fault::code("POLICY_DENIED"));
            }
            let provider = recorded.as_deref().or(declared);
            let current = crate::projects::project(db, p).await?;
            let policy = crate::projects::effective_policy(&current["policy"], task_kind);
            let rule = policy["roles"]["implementer"]["providers"].as_array();
            let is_eligible = provider.is_some_and(|provider| {
                matches!(provider, "codex" | "claude" | "t3")
                    && rule.is_some_and(|providers| providers.iter().any(|p| p == provider))
            });
            if !is_eligible {
                return Err(Fault::Rule(
                    "POLICY_DENIED",
                    json!({"eligible_providers":rule}),
                ));
            }
            Ok((false, session))
        }
        _ => Err(Fault::code("INVALID_INPUT")),
    }
}

async fn assignment_provenance<'a>(
    db: &mut PgConnection,
    p: &str,
    assignment: Option<&Value>,
    reason: Option<&'a Value>,
    actor: &Actor,
) -> Result<Option<(&'a str, Value)>, Fault> {
    if !assignment.is_some_and(|value| value["kind"] == "agent") {
        return Ok(None);
    }
    let reason = string(reason.ok_or(Error::InvalidInput)?, 2000, false)?;
    let (revision, at): (i64, String) = sqlx::query_as(
        "SELECT policy_revision::bigint,statement_timestamp()::text
        FROM checklist.projects WHERE id=$1",
    )
    .bind(p)
    .fetch_one(db)
    .await?;
    Ok(Some((
        reason,
        json!({"policy_revision":revision,"at":at,"actor":actor.principal,"origin":actor.origin()}),
    )))
}

async fn validate_tags(
    db: &mut PgConnection,
    p: &str,
    value: Option<&Value>,
) -> Result<Vec<String>, Fault> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let tags = value
        .as_array()
        .filter(|tags| tags.len() <= 200)
        .ok_or_else(|| Fault::code("INVALID_INPUT"))?;
    let mut seen = std::collections::HashSet::new();
    let mut ids = Vec::new();
    for tag in tags {
        let tag = id(tag)?;
        if seen.insert(tag) {
            ids.push(tag.to_owned());
        }
    }
    let existing: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.tags WHERE project_id=$1 AND id=ANY($2::text[])",
    )
    .bind(p)
    .bind(&ids)
    .fetch_one(db)
    .await?;
    if existing as usize != ids.len() {
        return Err(Fault::code("NOT_FOUND"));
    }
    Ok(ids)
}

async fn replace_tags(
    db: &mut PgConnection,
    p: &str,
    task: &str,
    tags: &[String],
) -> Result<(), Error> {
    sqlx::query("DELETE FROM checklist.ticket_tags WHERE project_id=$1 AND ticket_id=$2 AND NOT (tag_id=ANY($3::text[]))")
        .bind(p).bind(task).bind(tags).execute(&mut *db).await?;
    sqlx::query(
        "INSERT INTO checklist.ticket_tags(project_id,ticket_id,tag_id)
        SELECT $1,$2,unnest($3::text[]) ON CONFLICT DO NOTHING",
    )
    .bind(p)
    .bind(task)
    .bind(tags)
    .execute(db)
    .await?;
    Ok(())
}

async fn command_task(db: &mut PgConnection, p: &str, args: &Value) -> CommandResult {
    let r = match args.get("task_id") {
        Some(value) => raw(db, p, id(value)?).await?,
        None => task_ref(db, p, string(&args["key"], 4000, false)?).await?,
    };
    if r["purged"] == true {
        return Err(Fault::code("NOT_FOUND"));
    }
    revision(args, r["revision"].as_i64().ok_or(Error::Conflict)?)?;
    Ok(r)
}

fn assignment_kind(value: &Value) -> &str {
    value
        .as_str()
        .or(value["kind"].as_str())
        .unwrap_or("unassigned")
}

async fn edit(
    db: &mut PgConnection,
    p: &str,
    before: &Value,
    args: &Value,
    actor: &Actor,
    events: &mut Vec<EventDraft>,
) -> Result<i64, Fault> {
    let id = before["id"].as_str().ok_or(Error::Conflict)?;
    let patch = args["patch"]
        .as_object()
        .ok_or_else(|| Fault::code("INVALID_INPUT"))?;
    if patch.keys().any(|key| {
        !matches!(
            key.as_str(),
            "title"
                | "brief"
                | "kind"
                | "priority"
                | "order"
                | "planned_assignee"
                | "assignment_reason"
                | "epic_id"
                | "tag_ids"
                | "acceptance"
                | "readiness"
                | "starter_fields"
        )
    }) {
        return Err(Fault::code("INVALID_INPUT"));
    }
    let mut update = before.clone();
    for (key, value) in patch {
        update[key] = value.clone();
    }
    let title = string(&update["title"], 2000, false)?;
    let brief = update
        .get("brief")
        .map(|v| string(v, 65536, true))
        .transpose()?
        .unwrap_or_default();
    let kind = string(&update["kind"], 30, false)?;
    validate_kind(kind)?;
    if update["kind"] != before["kind"] && has_work(before) {
        return Err(Fault::code("CLAIM_CONFLICT"));
    }
    let priority = string(&update["priority"], 30, false)?;
    validate_priority(priority)?;
    let readiness = update["readiness"]
        .as_str()
        .filter(|s| matches!(*s, "draft" | "ready"))
        .ok_or_else(|| Fault::code("INVALID_INPUT"))?;
    if readiness == "ready" && brief.trim().is_empty() {
        return Err(Fault::code("NOT_READY"));
    }
    if patch.get("readiness").is_some_and(|v| v == "ready") && before["disposition"] == "superseded"
    {
        return Err(Fault::Rule(
            "TASK_SUPERSEDED",
            json!({"duplicate_of_task_id":before["duplicate_of_task_id"]}),
        ));
    }
    let epic = crate::projects::id(&update["epic_id"]).map_err(|_| Fault::code("EPIC_REQUIRED"))?;
    if before["epic_id"] != epic {
        return Err(Fault::Rule(
            "EPIC_MOVE_REQUIRED",
            json!({"from_epic_id":before["epic_id"],"task_revision":before["revision"]}),
        ));
    }
    if patch.contains_key("epic_id") {
        epics::record_membership(db, p, epic).await?;
    }
    let tags = if patch.contains_key("tag_ids") {
        Some(validate_tags(db, p, patch.get("tag_ids")).await?)
    } else {
        None
    };
    if let Some(tags) = &tags {
        replace_tags(db, p, id, tags).await?;
    }
    let assignment_patch = patch.contains_key("planned_assignee");
    let old = &before["planned_assignee"];
    let new = &update["planned_assignee"];
    let changed_assignment = assignment_patch
        && (assignment_kind(old) != assignment_kind(new)
            || (assignment_kind(new) == "agent" && old != new));
    let supplied_reason = if assignment_patch {
        retirement_safe(db, p, before).await?;
        let reason = patch.get("assignment_reason");
        if changed_assignment && assignment_kind(old) != "unassigned" && reason.is_none() {
            return Err(Fault::code("INVALID_INPUT"));
        }
        reason.map(|value| string(value, 4000, false)).transpose()?
    } else {
        None
    };
    let (owner, assignee) = if assignment_patch || patch.contains_key("kind") {
        assignment(db, p, kind, update.get("planned_assignee")).await?
    } else {
        (false, None)
    };
    let provenance = assignment_provenance(
        db,
        p,
        patch.get("planned_assignee"),
        patch.get("assignment_reason"),
        actor,
    )
    .await?;
    let acceptance_changes =
        i64::from(patch.contains_key("brief")) + i64::from(patch.contains_key("acceptance"));
    let order = update
        .get("order")
        .map(|v| v.as_i64().ok_or(Error::InvalidInput))
        .transpose()?;
    let mut details = json!({});
    for field in ["acceptance", "planned_assignee"] {
        if let Some(value) = patch.get(field) {
            details[field] = value.clone();
        }
    }
    if !assignment_patch && let Some(reason) = patch.get("assignment_reason") {
        details["assignment_reason"] = reason.clone();
    }
    let mut removed = serde_json::Map::new();
    let mut replace_starter_fields = false;
    if let Some(supplied) = patch.get("starter_fields") {
        replace_starter_fields = true;
        if let Some(fields) = starter_fields(Some(supplied), kind)? {
            details["starter_fields"] = fields;
        }
    } else if update["kind"] != before["kind"] {
        replace_starter_fields = true;
        if let Some(fields) = before["starter_fields"].as_object() {
            let mut kept = serde_json::Map::new();
            for (field, value) in fields {
                let target = if starter_limits(kind).iter().any(|(k, _)| *k == field) {
                    &mut kept
                } else {
                    &mut removed
                };
                target.insert(field.to_owned(), value.clone());
            }
            if !kept.is_empty() {
                details["starter_fields"] = Value::Object(kept);
            }
        }
    }
    if let Some(tags) = tags {
        details["tag_ids"] = json!(tags);
    }
    if let Some(reason) = supplied_reason {
        details["assignment_reason"] = json!(reason);
    }
    if let Some((reason, value)) = provenance {
        details["assignment_reason"] = json!(reason);
        details["assignment_provenance"] = value;
    }
    if acceptance_changes != 0 {
        details["acceptance_revision"] =
            json!(before["acceptance_revision"].as_i64().unwrap_or(1) + acceptance_changes);
    }
    let rev: i64 = sqlx::query_scalar("UPDATE checklist.tickets SET title=$3,brief=$4,kind=$5,priority=$6,
        readiness=$7,sort_order=$8,
        assigned_owner=CASE WHEN $13 THEN $9 ELSE assigned_owner END,
        assigned_session_id=CASE WHEN $13 THEN $10 ELSE assigned_session_id END,
        details=(details - (CASE WHEN $14 THEN ARRAY['starter_fields'] ELSE ARRAY[]::text[] END
                      || CASE WHEN $15 THEN ARRAY['assignment_reason'] ELSE ARRAY[]::text[] END)) || $11,
        current_manifest_id=CASE WHEN $12 THEN NULL ELSE current_manifest_id END,
        revision=revision+1,updated_at=statement_timestamp() WHERE project_id=$1 AND id=$2 RETURNING revision::bigint")
        .bind(p).bind(id).bind(title).bind(brief).bind(kind).bind(priority).bind(readiness).bind(order)
        .bind(owner).bind(assignee).bind(details).bind(acceptance_changes!=0).bind(assignment_patch).bind(replace_starter_fields).bind(changed_assignment).fetch_one(&mut *db).await?;
    let mut audit = json!({});
    if patch.contains_key("planned_assignee") {
        audit = json!({"origin":actor.origin(),"from_assignee":before["planned_assignee"],
            "to_assignee":update["planned_assignee"]});
        if let Some(reason) = supplied_reason.or_else(|| {
            (!changed_assignment)
                .then(|| before["assignment_reason"].as_str())
                .flatten()
        }) {
            audit["assignment_reason"] = json!(reason);
        }
    }
    if !removed.is_empty() {
        audit["removed_starter_fields"] = Value::Object(removed);
    }
    events.push(actor.event(p, id, "task", "task_edited", rev, audit));
    Ok(rev)
}

async fn status_for(db: &mut PgConnection, p: &str, category: &str) -> CommandResult {
    let status: Option<Value> = sqlx::query_scalar(
        "SELECT to_jsonb(s) FROM checklist.statuses s
        WHERE project_id=$1 AND category=$2 AND NOT retired ORDER BY storage_order LIMIT 1",
    )
    .bind(p)
    .bind(category)
    .fetch_optional(db)
    .await?;
    status.ok_or_else(|| Fault::code("INVALID_TRANSITION"))
}

async fn transition(
    db: &mut PgConnection,
    p: &str,
    task: &Value,
    args: &Value,
    actor: &Actor,
    events: &mut Vec<EventDraft>,
) -> Result<i64, Fault> {
    let task_id = task["id"].as_str().ok_or(Error::Conflict)?;
    let action = args["action"].as_str().unwrap_or("queue");
    let target = if let Some(raw) = args
        .get("target_status_id")
        .or_else(|| args.get("status_id"))
    {
        let target = id(raw)?;
        sqlx::query_scalar(
            "SELECT to_jsonb(s) FROM checklist.statuses s WHERE project_id=$1 AND id=$2",
        )
        .bind(p)
        .bind(target)
        .fetch_optional(&mut *db)
        .await?
        .ok_or(Error::NotFound)?
    } else {
        status_for(
            db,
            p,
            action_category(action).ok_or_else(|| Fault::code("INVALID_TRANSITION"))?,
        )
        .await?
    };
    let category = target["category"].as_str().ok_or(Error::Conflict)?;
    if target["retired"] == true || protected_transition(category) {
        return Err(Fault::code("INVALID_TRANSITION"));
    }
    retirement_safe(db, p, task).await?;
    let previous = task["status_category"].as_str().unwrap_or_default();
    let reopening = action == "reopen" || (closing(previous) && previous != category);
    let mandatory = reopening || category == "canceled" || category == "cancelled";
    let reason = args
        .get("reason")
        .map(|v| string(v, 4000, !mandatory))
        .transpose()?
        .unwrap_or_default();
    if mandatory && reason.trim().is_empty() {
        return Err(Fault::code("INVALID_INPUT"));
    }
    if reopening && category != "queued" {
        return Err(Fault::code("INVALID_TRANSITION"));
    }
    if category == "queued" {
        if task["archived"] == true || task["trashed"] == true {
            return Err(Fault::code("INVALID_TRANSITION"));
        }
        if !reopening && task["disposition"] == "superseded" {
            return Err(Fault::Rule(
                "TASK_SUPERSEDED",
                json!({"duplicate_of_task_id":task["duplicate_of_task_id"]}),
            ));
        }
    }
    if reopening && task["disposition"] == "superseded" {
        relations::reopen(db, p, task_id, actor, events).await?;
    }
    let terminal = closing(category);
    let rev: i64 = sqlx::query_scalar("UPDATE checklist.tickets SET status_id=$3,revision=revision+1,updated_at=statement_timestamp(),
        closed_at=CASE WHEN $4 THEN COALESCE(closed_at,statement_timestamp()) WHEN $5 THEN NULL ELSE closed_at END,
        close_activity_at=CASE WHEN $4 THEN statement_timestamp() WHEN $5 THEN NULL ELSE close_activity_at END,
        current_manifest_id=CASE WHEN $5 THEN NULL ELSE current_manifest_id END,
        details=CASE WHEN $5 THEN (details-'completed_at'-'release_hold') || jsonb_build_object('reopened_at',statement_timestamp())
                     ELSE details END WHERE project_id=$1 AND id=$2 RETURNING revision::bigint")
        .bind(p).bind(task_id).bind(target["id"].as_str()).bind(terminal).bind(reopening).fetch_one(&mut *db).await?;
    if terminal || reopening {
        crate::retention_records::ticket_status_changed(db, p, task_id).await?;
    }
    if terminal {
        finish_terminal_transition(db, p, task_id, actor, events).await?;
    }
    let display = actor.display(db, p).await?;
    events.push(actor.event(
        p,
        task_id,
        "task",
        "task_transitioned",
        rev,
        json!({"status":target["name"],"reason":reason,"actor_display":display,
        "from_status_id":task["status_id"],"to_status_id":target["id"]}),
    ));
    Ok(rev)
}

pub(crate) async fn finish_terminal_transition(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    actor: &Actor,
    events: &mut Vec<EventDraft>,
) -> Result<(), Fault> {
    events.extend(crate::communication::terminate_ticket_media(db, project, task).await?);
    let (_, membership_events) = crate::triages::reconcile_work(
        db,
        project,
        task,
        checklist_domain::triages::WorkEvent::Status,
        crate::triages::WorkAttribution {
            principal: &actor.principal,
            session: actor
                .proof
                .is_none()
                .then_some((&actor.issuer, actor.generation)),
            owner_proof: actor.proof,
        },
    )
    .await?;
    events.extend(membership_events);
    Ok(())
}

async fn archive(
    db: &mut PgConnection,
    p: &str,
    task: &Value,
    args: &Value,
    actor: &Actor,
    events: &mut Vec<EventDraft>,
) -> Result<i64, Fault> {
    retirement_safe(db, p, task).await?;
    let id = task["id"].as_str().ok_or(Error::Conflict)?;
    let action = args["action"].as_str().unwrap_or("archive");
    if action == "archive" && args["cleanup"] == true {
        return Err(Fault::code("INVALID_INPUT"));
    }
    let (archived, trashed) = match action {
        "archive" => (Some(true), None),
        "unarchive" => (Some(false), None),
        "trash" => (None, Some(true)),
        "restore" => (None, Some(false)),
        _ => return Err(Fault::code("INVALID_INPUT")),
    };
    if action == "unarchive" && args["undo"] == true && cleaned_originals(db, p, id).await? != 0 {
        return Err(Fault::code("UNDO_UNAVAILABLE"));
    }
    if action == "unarchive" {
        crate::retention_records::cancel_for_unarchive(db, p, id).await?;
    }
    let reason = args
        .get("reason")
        .map(|v| string(v, 4000, true))
        .transpose()?
        .unwrap_or_default();
    let rev: i64 = sqlx::query_scalar("UPDATE checklist.tickets SET archived=COALESCE($3,archived),trashed=COALESCE($4,trashed),
        details=details || CASE WHEN $3 IS TRUE THEN jsonb_build_object('archived_at',statement_timestamp())
            WHEN $4 IS TRUE THEN jsonb_build_object('trashed_at',statement_timestamp(),'trash_reason',$5::text) ELSE '{}'::jsonb END,
        revision=revision+1,updated_at=statement_timestamp() WHERE project_id=$1 AND id=$2 RETURNING revision::bigint")
        .bind(p).bind(id).bind(archived).bind(trashed).bind(reason).fetch_one(&mut *db).await?;
    let mut audit = json!({"origin":actor.origin()});
    if !reason.trim().is_empty() {
        audit["reason"] = json!(reason);
    }
    events.push(actor.event(p, id, "task", &format!("task_{action}"), rev, audit));
    Ok(rev)
}

async fn cleaned_originals(db: &mut PgConnection, p: &str, id: &str) -> Result<i64, Error> {
    Ok(sqlx::query_scalar(
        "SELECT count(*) FROM checklist.attachments
         WHERE project_id=$1 AND task_id=$2 AND availability='original_cleaned'",
    )
    .bind(p)
    .bind(id)
    .fetch_one(db)
    .await?)
}
