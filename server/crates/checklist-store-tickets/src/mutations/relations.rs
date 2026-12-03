mod importing;
use super::{Effects, command_task, get, raw, retirement_safe};
use crate::sql_edge;
use checklist_domain::tickets::relation_kind;
use checklist_store_core::Error;
use checklist_store_events::EventDraft;
use checklist_store_projects::{
    Actor, CommandResult, Fault, id, new_id, project, revision, string,
};
use serde_json::{Value, json};
use sqlx::PgConnection;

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
    events.push(actor.event(p, (task, "task"), "duplicate_reopened", rev, json!({})));
    Ok(())
}

async fn duplicate(
    db: &mut PgConnection,
    p: &str,
    source: &Value,
    target: &str,
    redirect_relation: Option<&str>,
    effects: &mut Effects<'_>,
) -> Result<(), Fault> {
    retirement_safe(db, p, source).await?;
    let id = source["id"].as_str().ok_or(Error::Conflict)?;
    sqlx::query("UPDATE checklist.tickets SET details=details || jsonb_build_object('disposition','superseded','duplicate_of_task_id',$3::text)
        WHERE project_id=$1 AND id=$2").bind(p).bind(id).bind(target).execute(&mut *db).await?;
    effects.finish(db, p, id).await?;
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
    effects: &mut Effects<'_>,
) -> CommandResult {
    let task = command_task(db, p, args).await?;
    let source = task["id"].as_str().ok_or(Error::Conflict)?;
    let action = args["action"].as_str().unwrap_or("add");
    let (event_kind, edge, mut data) = match action {
        "remove" => (
            "relation_removed",
            remove_link(db, p, source, args).await?,
            json!({}),
        ),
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
                duplicate(db, p, &task, target, Some(&relation), effects).await?;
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
    effects.events.push(
        effects
            .actor
            .event(p, (source, "task"), event_kind, rev, data),
    );
    Ok(json!({"relation":edge,"task":get(db,p,source).await?}))
}

async fn remove_link(db: &mut PgConnection, p: &str, source: &str, args: &Value) -> CommandResult {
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
    Ok(edge)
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
    effects: &mut Effects<'_>,
) -> CommandResult {
    importing::apply(db, p, args, effects).await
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
