mod conflicts;
mod operation;
mod phases;
mod preview;
mod readiness;
mod recovery;
mod triage;
mod validation;
use super::{
    Effects, TriageMembershipChange, TriageRestore, archive, assignment_kind, bump_revision, edit,
    retirement_safe, transition, validate_transition,
};
use checklist_domain::identity::Digest;
use checklist_store_admission::{proof::CommandId, read_receipt_payload};
use checklist_store_core::{Error, ticket_batch};
use checklist_store_projects::{Actor, CommandResult, Fault, epics, id, revision, string};
use operation::perform;
use serde_json::{Value, json};
use sqlx::{Connection, PgConnection};
use std::collections::{HashMap, HashSet};

pub(super) async fn apply(
    db: &mut PgConnection,
    p: &str,
    method: &str,
    args: &Value,
    effects: &mut Effects<'_>,
) -> CommandResult {
    let undo = method == "task_bulk_undo";
    let (tasks, preview) = selection(args, undo)?;
    let orig = if undo {
        Some(original(db, p, args, effects.actor).await?)
    } else {
        None
    };
    let change = orig.as_ref().map_or(&args["changes"], |r| &r["changes"]);
    let kind = change["kind"].as_str().ok_or(Error::InvalidInput)?;
    if !undo {
        validation::validate(db, p, kind, change).await?;
    }
    let (mut cache, ev_start) = (BatchCache::default(), effects.events.len());
    let (rows, count) = Box::pin(phases::run(
        db,
        p,
        tasks,
        (change, orig.as_ref(), args, kind, preview),
        &mut cache,
        effects,
    ))
    .await?;
    let mut receipt = json!({
        "kind": method, "project_id": p, "command_id": effects.actor.command_id, "preview": preview,
        "rows": rows, "affected_count": count,
        "changes": args.get("changes").cloned().unwrap_or(json!({})),
        "files_notice": "Unarchiving does not restore cleaned files."
    });
    triage::record_auto_archives(&mut receipt, &effects.events[ev_start..]);
    Ok(receipt)
}

fn selection(args: &Value, undo: bool) -> Result<(&[Value], bool), Fault> {
    let tasks = args["tasks"]
        .as_array()
        .filter(|r| (1..=200).contains(&r.len()));
    let tasks = tasks.ok_or(Error::InvalidInput)?;
    let pv = match args.get("preview") {
        Some(v) => v.as_bool().ok_or(Error::InvalidInput)?,
        None => true,
    };
    let mem = !undo && args["changes"]["kind"] == "triage";
    phases::validate_selection(tasks, mem)?;
    if mem && !pv {
        triage::require_snapshots(tasks)?;
    }
    Ok((tasks, pv))
}

async fn original(
    db: &mut PgConnection,
    p: &str,
    args: &Value,
    actor: &Actor,
) -> Result<Value, Fault> {
    let cid = string(&args["original_command_id"], 100, false)?
        .parse::<CommandId>()?
        .to_string();
    let q = sqlx::query_as::<_, (Option<Value>, Option<uuid::Uuid>)>(
        "SELECT result::jsonb,payload_id FROM checklist.commands
         WHERE principal=$1 AND project_id=$2 AND command_id=$3 AND method='task_bulk_edit'
           AND state='succeeded' AND replay_until>statement_timestamp()",
    );
    let q = q.bind(&actor.principal).bind(p).bind(cid);
    let data = match q.fetch_optional(&mut *db).await? {
        Some((Some(d), None)) => d,
        Some((None, Some(pid))) => read_receipt_payload(db, pid).await?,
        _ => return Err(Fault::code("UNDO_UNAVAILABLE")),
    };
    if data["kind"] != "task_bulk_edit"
        || data["preview"] != false
        || data["project_id"] != p
        || !data["rows"].is_array()
    {
        return Err(Fault::code("UNDO_UNAVAILABLE"));
    }
    Ok(data)
}

#[derive(Default)]
struct BatchCache {
    progress: HashMap<String, String>,
    memberships: HashMap<String, Vec<Value>>,
    target_triage: Option<String>,
}

#[derive(Clone, Copy)]
struct Mutation<'a> {
    change: &'a Value,
    original: Option<&'a Value>,
    args: &'a Value,
    cache: &'a BatchCache,
}

async fn undo_row<'a>(
    _db: &mut PgConnection,
    _p: &str,
    tid: &str,
    _task: &Value,
    m: &Mutation<'a>,
) -> Result<&'a Value, Fault> {
    let orig = m.original.ok_or_else(|| Fault::code("UNDO_UNAVAILABLE"))?;
    let rows = orig["rows"]
        .as_array()
        .ok_or_else(|| Fault::code("UNDO_UNAVAILABLE"))?;
    let row = rows
        .iter()
        .find(|r| r["task_id"] == tid)
        .ok_or_else(|| Fault::code("UNDO_UNAVAILABLE"))?;
    let cur = m.cache.progress.get(tid).ok_or(Error::Conflict)?;
    if row["progress"] != *cur {
        return Err(Fault::code("UNDO_UNAVAILABLE"));
    }
    Ok(row)
}

fn undo_field(kind: &str, change: &Value) -> Result<&'static str, Fault> {
    checklist_domain::tickets::bulk_undo_field(kind, change["action"].as_str())
        .ok_or_else(|| Fault::code("UNDO_UNAVAILABLE"))
}

fn ids(value: &Value) -> Vec<&str> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

type MembershipMap = HashMap<String, Vec<Value>>;

pub(super) async fn memberships_many(
    db: &mut PgConnection,
    p: &str,
    tasks: &[&str],
) -> Result<MembershipMap, Error> {
    let mut map = MembershipMap::new();
    if !tasks.is_empty() {
        let rows: Vec<(String, Value)> = sqlx::query_as(include_str!("bulk/memberships_many.sql"))
            .bind(p)
            .bind(tasks)
            .fetch_all(db)
            .await?;
        for (tid, row) in rows {
            map.entry(tid).or_default().push(row);
        }
    }
    Ok(map)
}

pub(super) async fn progress_many(
    db: &mut PgConnection,
    p: &str,
    tickets: &HashMap<String, Value>,
) -> Result<HashMap<String, String>, Error> {
    if tickets.is_empty() {
        return Ok(HashMap::new());
    }
    let tids: Vec<&str> = tickets.keys().map(String::as_str).collect();
    let q = sqlx::query_as::<_, ticket_batch::ProgressRow>(include_str!("bulk/progress_many.sql"));
    ticket_batch::progress_digests(tickets, q.bind(p).bind(&tids).fetch_all(db).await?)
}
