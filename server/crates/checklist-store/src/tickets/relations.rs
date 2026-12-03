use super::{command_task, get, raw, retirement_safe, task_ref};
use crate::{
    Error,
    events::EventDraft,
    projects::{Actor, CommandResult, Fault, id, new_id, project, revision, string},
};
use checklist_domain::tickets::relation_kind;
use serde_json::{Value, json};
use sqlx::PgConnection;

macro_rules! sql_edge { () => { "r.details || jsonb_strip_nulls(jsonb_build_object(
    'id',r.id,'project_id',r.project_id,'revision',r.revision,'source_task_id',r.source_task_id,
    'target_task_id',CASE WHEN r.state <> 'unresolved' AND r.details->>'original_target_task_id' IS NULL THEN r.target_task_id END,
    'relation',r.relation,'required',r.required,'state',r.state,'created_at',r.created_at))" }; }

type PrerequisiteRow = (
    Value,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<i64>,
    Option<String>,
    Option<String>,
    Option<bool>,
    Option<bool>,
    Option<bool>,
    Option<String>,
);

pub(crate) async fn prerequisites(
    db: &mut PgConnection,
    p: &str,
    task: &str,
) -> Result<Vec<Value>, Error> {
    let rows: Vec<PrerequisiteRow> =
        sqlx::query_as(concat!("SELECT ",sql_edge!(),", t.id::text,t.key,t.title,t.revision::bigint,s.category,s.name,t.purged,
            t.archived,t.trashed,t.details->>'disposition' FROM checklist.relations r LEFT JOIN checklist.tickets t
            ON t.project_id=r.project_id AND t.id=r.target_task_id AND r.state<>'unresolved'
            LEFT JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
            WHERE r.project_id=$1 AND r.source_task_id=$2 AND r.state<>'removed' AND r.relation='depends_on'
            ORDER BY r.created_at NULLS FIRST,r.id LIMIT 1001"))
        .bind(p).bind(task).fetch_all(db).await?;
    if rows.len() > 1000 {
        return Err(Error::Conflict);
    }
    Ok(rows.into_iter().map(|(edge,id,key,title,revision,category,status,purged,archived,trashed,disposition)| {
        let mut data = json!({"relation_id":edge["id"],"required":edge["required"].as_bool().unwrap_or(true),"state":edge["state"]});
        if let Some(target)=id {
            let category = if purged==Some(true) { "purged" } else { category.as_deref().unwrap_or("unknown") };
            let disposition = disposition.as_deref().unwrap_or("open");
            let key = key.as_deref().unwrap_or(&target);
            let satisfied = category=="done" && trashed!=Some(true) && disposition!="superseded";
            let status = if purged==Some(true) {"Purged ticket"} else {status.as_deref().unwrap_or("Unknown")};
            let title = title.as_deref().unwrap_or("");
            data["resolved"]=json!(true);
            data["satisfied"]=json!(satisfied);
            data["task_id"]=json!(target);
            data["key"]=json!(key);
            data["title"]=json!(title);
            data["task_revision"]=json!(revision.unwrap_or(1));
            data["status_category"]=json!(category);
            data["status_name"]=json!(status);
            data["archived"]=json!(archived.unwrap_or(false));
            data["trashed"]=json!(trashed.unwrap_or(false));
            data["disposition"]=json!(disposition);
            let condition = if purged==Some(true) {"purged"} else if trashed==Some(true) {"trashed"} else if disposition=="superseded" {"superseded duplicate"} else {category};
            if !satisfied {
                data["reason"]=json!(format!("Prerequisite {key} {title:?} must be Done (currently {condition}). Canceled work does not satisfy a prerequisite."));
            }
        } else {
            let reference=edge["target_legacy_ref"].as_str().or(edge["original_target_task_id"].as_str()).unwrap_or("unknown ticket");
            data["resolved"]=json!(false);
            data["satisfied"]=json!(false);
            data["legacy_reference"]=json!(reference);
            data["reason"]=json!(format!("Unresolved prerequisite: {reference}."));
        }
        data
    }).collect())
}

pub(super) async fn canonical(
    db: &mut PgConnection,
    p: &str,
    task: &str,
    initial: &Value,
) -> Result<String, Error> {
    if initial["duplicate_of_task_id"].is_null() {
        return Ok(task.to_owned());
    }
    let terminal: Option<String> = sqlx::query_scalar("WITH RECURSIVE route(id,next) AS (
        SELECT id,details->>'duplicate_of_task_id' FROM checklist.tickets WHERE project_id=$1 AND id=$2
        UNION SELECT t.id,t.details->>'duplicate_of_task_id' FROM route r JOIN checklist.tickets t
        ON t.project_id=$1 AND t.id=r.next
    ) SELECT id::text FROM route WHERE next IS NULL")
        .bind(p).bind(task).fetch_optional(db).await?;
    terminal.ok_or(Error::Conflict)
}

async fn aliases(db: &mut PgConnection, p: &str, task: Option<&str>) -> Result<Vec<Value>, Error> {
    Ok(sqlx::query_scalar(
        "SELECT details || jsonb_strip_nulls(jsonb_build_object('id',id,'project_id',project_id,
        'task_id',task_id,'revision',revision,'state',state,'created_at',created_at))
        FROM checklist.workflow_records WHERE project_id=$1 AND ($2::text IS NULL OR task_id=$2) AND family='task_alias'
        ORDER BY created_at NULLS FIRST,id LIMIT 1001",
    )
    .bind(p)
    .bind(task)
    .fetch_all(db)
    .await?)
}

pub(crate) async fn relation_list(
    db: &mut PgConnection,
    p: &str,
    reference: Option<&str>,
) -> Result<Value, Error> {
    let task = match reference {
        Some(reference) => Some(task_ref(db, p, reference).await?),
        None => None,
    };
    let id = task.as_ref().and_then(|task| task["id"].as_str());
    let rows: Vec<Value> = sqlx::query_scalar(concat!(
        "SELECT ",
        sql_edge!(),
        " FROM checklist.relations r
        WHERE r.project_id=$1 AND ($2::text IS NULL OR r.source_task_id=$2 OR r.target_task_id=$2)
        AND r.state<>'removed' ORDER BY r.created_at NULLS FIRST,r.id LIMIT 1001"
    ))
    .bind(p)
    .bind(id)
    .fetch_all(&mut *db)
    .await?;
    let aliases = aliases(db, p, id).await?;
    if rows.len() > 1000 || aliases.len() > 1000 {
        return Err(Error::Conflict);
    }
    let (Some(task), Some(id)) = (task.as_ref(), id) else {
        return Ok(json!({"relations":rows,"aliases":aliases}));
    };
    let canonical = canonical(db, p, id, task).await?;
    let projected = super::projection(db, p, task.clone()).await?;
    let fields = [
        "prerequisites",
        "prerequisite_ids",
        "required_prerequisite_ids",
        "prerequisite_blockers",
        "prerequisites_satisfied",
        "queue_eligible",
        "pickup_eligible",
        "canonical_task_id",
        "blocked_reason",
        "effective_readiness",
    ];
    let mut eligibility = json!({"canonical_task_id":canonical});
    for field in fields {
        if let Some(value) = projected.get(field) {
            eligibility[field] = value.clone();
        }
    }
    Ok(json!({"relations":rows,"aliases":aliases,"eligibility":eligibility}))
}

async fn validate(
    db: &mut PgConnection,
    p: &str,
    source: &str,
    target: &str,
    kind: &str,
    state: &str,
) -> Result<(), Fault> {
    if !relation_kind(kind) {
        return Err(Fault::code("INVALID_INPUT"));
    }
    if source == target {
        return Err(Fault::code("RELATION_CYCLE"));
    }
    if state == "removed" {
        return Ok(());
    }
    let duplicate: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.relations WHERE project_id=$1
        AND relation=$4 AND state<>'removed' AND ((source_task_id=$2 AND target_task_id=$3)
            OR ($4='related_to' AND source_task_id=$3 AND target_task_id=$2)))",
    )
    .bind(p)
    .bind(source)
    .bind(target)
    .bind(kind)
    .fetch_one(&mut *db)
    .await?;
    if duplicate {
        return Err(Fault::code("RELATION_EXISTS"));
    }
    if matches!(kind, "depends_on" | "parent_child" | "duplicate_of") {
        if kind == "duplicate_of" {
            let prior: Option<String> = sqlx::query_scalar(
                "SELECT details->>'duplicate_of_task_id' FROM checklist.tickets
                WHERE project_id=$1 AND id=$2",
            )
            .bind(p)
            .bind(source)
            .fetch_one(&mut *db)
            .await?;
            if prior.as_deref().is_some_and(|id| id != target) {
                return Err(Fault::code("ALIAS_CONFLICT"));
            }
        }
        let cycle: bool = sqlx::query_scalar("WITH RECURSIVE path(id) AS (
            SELECT $3::text COLLATE \"C\" UNION
            SELECT next.id FROM path s CROSS JOIN LATERAL (
                SELECT target_task_id::text AS id FROM checklist.relations
                WHERE project_id=$1 AND source_task_id=s.id AND relation=$4 AND state<>'removed'
                UNION SELECT details->>'duplicate_of_task_id' FROM checklist.tickets
                    WHERE $4='duplicate_of' AND project_id=$1 AND id=s.id AND details ? 'duplicate_of_task_id'
            ) next
        ) SELECT EXISTS(SELECT 1 FROM path WHERE id=$2)")
            .bind(p).bind(source).bind(target).bind(kind).fetch_one(&mut *db).await?;
        if cycle {
            return Err(Fault::code("RELATION_CYCLE"));
        }
    }
    Ok(())
}

pub(super) async fn reopen(
    db: &mut PgConnection,
    p: &str,
    task: &str,
    actor: &Actor,
    events: &mut Vec<EventDraft>,
) -> Result<(), Error> {
    sqlx::query(
        "UPDATE checklist.relations SET state='removed',revision=revision+1,
        details=details || jsonb_build_object('removed_at',statement_timestamp())
        WHERE project_id=$1 AND source_task_id=$2 AND relation='duplicate_of' AND state<>'removed'",
    )
    .bind(p)
    .bind(task)
    .execute(&mut *db)
    .await?;
    sqlx::query("UPDATE checklist.workflow_records SET state='retired',revision=revision+1 WHERE project_id=$1
        AND task_id=$2 AND family='task_alias' AND details->>'namespace'='duplicate_redirect' AND state='active'")
        .bind(p).bind(task).execute(&mut *db).await?;
    let rev: i64 = sqlx::query_scalar("UPDATE checklist.tickets SET details=(details-'duplicate_of_task_id') || '{\"disposition\":\"open\"}'
        WHERE project_id=$1 AND id=$2 RETURNING revision::bigint").bind(p).bind(task).fetch_one(&mut *db).await?;
    events.push(actor.event(p, task, "task", "duplicate_reopened", rev, json!({})));
    Ok(())
}

async fn duplicate(
    db: &mut PgConnection,
    p: &str,
    source: &Value,
    target: &str,
    redirect_relation: Option<&str>,
    actor: &Actor,
    events: &mut Vec<EventDraft>,
) -> Result<(), Fault> {
    retirement_safe(db, p, source).await?;
    let id = source["id"].as_str().ok_or(Error::Conflict)?;
    sqlx::query("UPDATE checklist.tickets SET details=details || jsonb_build_object('disposition','superseded','duplicate_of_task_id',$3::text)
        WHERE project_id=$1 AND id=$2").bind(p).bind(id).bind(target).execute(&mut *db).await?;
    super::finish_terminal_transition(db, p, id, actor, events).await?;
    if let Some(relation) = redirect_relation {
        sqlx::query("INSERT INTO checklist.workflow_records (id,project_id,task_id,family,revision,state,created_at,details)
            VALUES($1,$2,$3,'task_alias',1,'active',statement_timestamp(),$4)").bind(new_id()).bind(p).bind(id)
            .bind(json!({"namespace":"duplicate_redirect","alias":source["key"],"target_task_id":target,"relation_id":relation}))
            .execute(&mut *db).await?;
    }
    Ok(())
}

pub(super) async fn link(
    db: &mut PgConnection,
    p: &str,
    args: &Value,
    actor: &Actor,
    events: &mut Vec<EventDraft>,
) -> CommandResult {
    let task = command_task(db, p, args).await?;
    let source = task["id"].as_str().ok_or(Error::Conflict)?;
    let action = args["action"].as_str().unwrap_or("add");
    let (event_kind, edge, mut data) = match action {
        "remove" => {
            let target = args.get("target_task_id").map(id).transpose()?;
            if let Some(target) = target {
                raw(db, p, target).await?;
            }
            let kind = args["relation"].as_str();
            let relation = args.get("relation_id").map(id).transpose()?;
            if relation.is_none() && (target.is_none() || kind.is_none()) {
                return Err(Fault::code("INVALID_INPUT"));
            }
            let mut edge: Value = sqlx::query_scalar(concat!("UPDATE checklist.relations r SET state='removed',
                revision=revision+1,details=details || jsonb_build_object('removed_at',statement_timestamp()) WHERE project_id=$1
                AND state<>'removed' AND (
                    ($5::text IS NOT NULL AND id=$5 AND source_task_id=$2
                     AND ($3::text IS NULL OR target_task_id=$3) AND ($4::text IS NULL OR relation=$4))
                    OR ($5::text IS NULL AND relation=$4 AND ((source_task_id=$2 AND target_task_id=$3)
                    OR (relation='related_to' AND source_task_id=$3 AND target_task_id=$2))))
                RETURNING ",sql_edge!())).bind(p).bind(source).bind(target).bind(kind).bind(relation)
                .fetch_optional(&mut *db).await?.ok_or(Error::NotFound)?;
            edge["revision"] = json!(edge["revision"].as_i64().ok_or(Error::Conflict)? - 1);
            ("relation_removed", edge, json!({}))
        }
        "add" => {
            let target = id(&args["target_task_id"])?;
            let kind = string(&args["relation"], 40, false)?;
            let required = args
                .get("required")
                .map(|v| v.as_bool().ok_or(Error::InvalidInput))
                .transpose()?
                .unwrap_or(true);
            raw(db, p, target).await?;
            validate(db, p, source, target, kind, "active").await?;
            let relation = new_id();
            if kind == "duplicate_of" {
                duplicate(db, p, &task, target, Some(&relation), actor, events).await?;
            }
            let edge = sqlx::query_scalar(concat!("INSERT INTO checklist.relations AS r
                (project_id,id,revision,source_task_id,target_task_id,relation,required,state,created_at)
                VALUES($1,$2,1,$3,$4,$5,$6,'active',statement_timestamp()) RETURNING ",sql_edge!()))
                .bind(p).bind(&relation).bind(source).bind(target).bind(kind).bind(required).fetch_one(&mut *db).await?;
            (
                "relation_added",
                edge,
                json!({"relation":kind,"target_task_id":target}),
            )
        }
        _ => return Err(Fault::code("INVALID_INPUT")),
    };
    let rev = bump(db, p, source).await?;
    data["relation_id"] = edge["id"].clone();
    events.push(actor.event(p, source, "task", event_kind, rev, data));
    Ok(json!({"relation":edge,"task":get(db,p,source).await?}))
}

async fn bump(db: &mut PgConnection, p: &str, task: &str) -> Result<i64, Error> {
    Ok(sqlx::query_scalar(
        "UPDATE checklist.tickets SET revision=revision+1,updated_at=statement_timestamp()
        WHERE project_id=$1 AND id=$2 RETURNING revision::bigint",
    )
    .bind(p)
    .bind(task)
    .fetch_one(db)
    .await?)
}

pub(super) async fn import(
    db: &mut PgConnection,
    p: &str,
    args: &Value,
    actor: &Actor,
    events: &mut Vec<EventDraft>,
) -> CommandResult {
    let proj = project(db, p).await?;
    let rev = proj["revision"].as_i64().ok_or(Error::Conflict)?;
    revision(args, rev)?;
    let mut lists = [Vec::new(), Vec::new()];
    for (family, result) in ["relations", "aliases"].into_iter().zip(lists.iter_mut()) {
        let Some(items) = args.get(family) else {
            continue;
        };
        for supplied in items
            .as_array()
            .filter(|items| items.len() <= 1000)
            .ok_or(Error::InvalidInput)?
        {
            let key = uuid::Uuid::parse_str(id(&supplied["id"])?)
                .map_err(|_| Fault::code("IDENTITY_CONFLICT"))?;
            let key = key.to_string();
            let exists = canonical_record_exists(db, &key).await?;
            if exists {
                return Err(Fault::code("IDENTITY_CONFLICT"));
            }
            let mut data = supplied.clone();
            data["id"] = json!(key);
            if data.get("created_at").is_none() {
                let created: String =
                    sqlx::query_scalar("SELECT to_jsonb(statement_timestamp()) #>> '{}'")
                        .fetch_one(&mut *db)
                        .await?;
                data["created_at"] = json!(created);
            }
            data["project_id"] = json!(p);
            data["revision"] = json!(supplied["revision"].as_i64().unwrap_or(1).max(1));
            data["imported_by"] = json!(actor.principal);
            data["import_origin"] = json!(actor.origin());
            if actor.proof.is_none() {
                data["origin"] = json!("agent");
                data["author"] = json!(actor.principal);
            }

            if family == "relations" {
                let source = id(&supplied["source_task_id"])?;
                let task = raw(db, p, source).await?;
                let kind = string(&supplied["relation"], 40, false)?;
                if !relation_kind(kind) {
                    return Err(Fault::code("INVALID_INPUT"));
                }
                let mut state = supplied["state"].as_str().unwrap_or("active");
                if !matches!(state, "active" | "unresolved" | "removed") {
                    return Err(Fault::code("INVALID_INPUT"));
                }
                let target = supplied.get("target_task_id").map(id).transpose()?;
                let fallback = supplied["original_target_task_id"]
                    .as_str()
                    .or(supplied["target_legacy_ref"].as_str());
                let target_ref = target.or(fallback).ok_or(Error::InvalidInput)?;
                if !checklist_domain::identity::identifier_valid(target_ref) {
                    return Err(Fault::code("INVALID_INPUT"));
                }
                let exists: Option<bool> = sqlx::query_scalar(
                    "SELECT bool_or(project_id=$1) FROM checklist.tickets WHERE id=$2",
                )
                .bind(p)
                .bind(target_ref)
                .fetch_one(&mut *db)
                .await?;
                if exists == Some(false) {
                    return Err(Fault::code("NOT_FOUND"));
                }
                if exists.is_none() {
                    if state != "removed" {
                        state = "unresolved";
                    }
                    data["original_target_task_id"] = json!(target_ref);
                    if data["target_legacy_ref"].is_null() {
                        data["target_legacy_ref"] = json!(target_ref);
                    }
                    data.as_object_mut()
                        .ok_or(Error::InvalidInput)?
                        .remove("target_task_id");
                }
                validate(db, p, source, target_ref, kind, state).await?;
                let required = supplied
                    .get("required")
                    .map(|v| v.as_bool().ok_or(Error::InvalidInput))
                    .transpose()?;
                data["state"] = json!(state);
                if state == "active" && kind == "duplicate_of" {
                    duplicate(db, p, &task, target_ref, None, actor, events).await?;
                    bump(db, p, source).await?;
                }
                sqlx::query("INSERT INTO checklist.relations (project_id,id,revision,source_task_id,target_task_id,relation,required,state,created_at,details)
                    VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9::text::timestamptz,$10)")
                    .bind(p).bind(&key).bind(data["revision"].as_i64()).bind(source).bind(target_ref).bind(kind).bind(required).bind(state)
                    .bind(data["created_at"].as_str()).bind(&data).execute(&mut *db).await?;
            } else {
                let task = id(&supplied["task_id"])?;
                raw(db, p, task).await?;
                if let Some(target) = supplied.get("target_task_id") {
                    raw(db, p, id(target)?).await?;
                }
                let namespace = string(&supplied["namespace"], 200, false)?;
                let value = string(&supplied["alias"], 4000, false)?;
                let conflict: bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM checklist.workflow_records
                    WHERE project_id=$1 AND family='task_alias' AND details->>'namespace'=$2 AND details->>'alias'=$3 AND task_id<>$4)")
                    .bind(p).bind(namespace).bind(value).bind(task).fetch_one(&mut *db).await?;
                if conflict {
                    return Err(Fault::code("ALIAS_CONFLICT"));
                }
                sqlx::query("INSERT INTO checklist.workflow_records (id,project_id,task_id,family,revision,state,created_at,details)
                    VALUES($1,$2,$3,'task_alias',$4,$5,$6::text::timestamptz,$7)")
                    .bind(&key).bind(p).bind(task).bind(data["revision"].as_i64()).bind(data["state"].as_str())
                    .bind(data["created_at"].as_str()).bind(&data).execute(&mut *db).await?;
            }
            result.push(data);
        }
    }
    sqlx::query("UPDATE checklist.projects SET revision=revision+1,updated_at=statement_timestamp() WHERE id=$1")
        .bind(p).execute(&mut *db).await?;
    events.push(actor.event(
        p,
        p,
        "project",
        "relations_imported",
        rev + 1,
        json!({
            "relation_ids":lists[0].iter().map(|v| &v["id"]).collect::<Vec<_>>(),
            "alias_ids":lists[1].iter().map(|v| &v["id"]).collect::<Vec<_>>()
        }),
    ));
    Ok(json!({"relations":lists[0],"aliases":lists[1],
        "unresolved":lists[0].iter().filter(|v|v["state"]=="unresolved").collect::<Vec<_>>()}))
}

// Relation imports accept supplied IDs. The reference fence serializes this
// check with other imports and writes to the indexed domain families.
async fn canonical_record_exists(db: &mut PgConnection, id: &str) -> Result<bool, Error> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (
            SELECT 1 FROM checklist.projects WHERE id=$1 UNION ALL
            SELECT 1 FROM checklist.tickets WHERE id=$1 UNION ALL
            SELECT 1 FROM checklist.epics WHERE id=$1 UNION ALL
            SELECT 1 FROM checklist.triages WHERE id=$1 UNION ALL
            SELECT 1 FROM checklist.statuses WHERE id=$1 UNION ALL
            SELECT 1 FROM checklist.tags WHERE id=$1 UNION ALL
            SELECT 1 FROM checklist.relations WHERE id=$1 UNION ALL
            SELECT 1 FROM checklist.sessions WHERE id=$1 UNION ALL
            SELECT 1 FROM checklist.triage_memberships WHERE id=$1 UNION ALL
            SELECT 1 FROM checklist.triage_orchestrations WHERE id=$1 UNION ALL
            SELECT 1 FROM checklist.attempts WHERE id=$1 UNION ALL
            SELECT 1 FROM checklist.manifests WHERE id=$1 UNION ALL
            SELECT 1 FROM checklist.review_requests WHERE id=$1 UNION ALL
            SELECT 1 FROM checklist.reviews WHERE id=$1 UNION ALL
            SELECT 1 FROM checklist.findings WHERE id=$1 UNION ALL
            SELECT 1 FROM checklist.human_requests WHERE id=$1 UNION ALL
            SELECT 1 FROM checklist.request_responses WHERE id=$1 UNION ALL
            SELECT 1 FROM checklist.direction_dispositions WHERE id=$1 UNION ALL
            SELECT 1 FROM checklist.conversations WHERE id=$1 UNION ALL
            SELECT 1 FROM checklist.messages WHERE id=$1 UNION ALL
            SELECT 1 FROM checklist.handoffs WHERE id=$1 UNION ALL
            SELECT 1 FROM checklist.deliveries WHERE id=$1 UNION ALL
            SELECT 1 FROM checklist.attachments WHERE id=$1 UNION ALL
            SELECT 1 FROM checklist.storage_holds WHERE id=$1 UNION ALL
            SELECT 1 FROM checklist.cleanup_previews WHERE id=$1 UNION ALL
            SELECT 1 FROM checklist.storage_jobs WHERE id=$1 UNION ALL
            SELECT 1 FROM checklist.backup_generations WHERE id=$1 UNION ALL
            SELECT 1 FROM checklist.orchestrator_designations WHERE id=$1::text::uuid UNION ALL
            SELECT 1 FROM checklist.project_revisions WHERE id=$1 UNION ALL
            SELECT 1 FROM checklist.batches WHERE id=$1 UNION ALL
            SELECT 1 FROM checklist.workflow_records WHERE id=$1 UNION ALL
            SELECT 1 FROM checklist.import_records WHERE id=$1 UNION ALL
            SELECT 1 FROM checklist.media_records WHERE id=$1
        )",
    )
    .bind(id)
    .fetch_one(db)
    .await?)
}
