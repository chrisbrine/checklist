use super::{Admission, Fault, actor, exact_revision, media, round, rule};
use checklist_domain::media_decisions::entity;
use checklist_store_core::{Error, lock_project_work};
use checklist_store_retention_effects::{CleanupTarget, advance_removal};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::{collections::BTreeMap, time::Instant};
use uuid::Uuid;

mod capture;
mod history;
mod inventory;
mod journal;
mod projection;

pub use history::check_deletion_projection;
use inventory::{ReferenceScope, files, records, references};
pub use journal::{Prepared, Step};
pub(super) use projection::read;
pub use projection::recheck_round_item;

const MAX_ROWS: i64 = 100_000;
const MAX_ROW_BYTES: i64 = 4 * 1024 * 1024;
const MAX_TOTAL_BYTES: i64 = 16 * 1024 * 1024;

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize, sqlx::FromRow)]
struct Owned {
    id: String,
    family: String,
    witness: Vec<u8>,
    bytes: i64,
    payload_id: Option<Uuid>,
}

#[derive(Debug, Deserialize, PartialEq, Serialize, sqlx::FromRow)]
struct Descriptor {
    object_id: Uuid,
    revision: i64,
    size: i64,
    sha256: String,
    kind: String,
    representation: String,
    ticket_id: Option<String>,
    reason: Option<String>,
}

pub struct Plan {
    round_id: String,
    revision: i64,
    owned: Vec<Owned>,
    capture: capture::Inventory,
    import_pending: bool,
    files: Vec<Descriptor>,
    history: history::Plan,
    graph_seconds: f64,
    references_seconds: f64,
    cleanup_seconds: f64,
    history_seconds: f64,
}

impl Plan {
    fn ids(&self) -> Vec<&str> {
        self.owned
            .iter()
            .map(|row| row.id.as_str())
            .chain(self.capture.ids())
            .collect()
    }

    fn history_members(&self) -> Vec<(&str, &str)> {
        history_members(&self.owned, &self.capture)
    }

    fn changed(&self, check: &str, family: &str, id: &str, elapsed: f64) -> Fault {
        Fault::Rule(
            "MEDIA_CONTEXT_CHANGED",
            json!({
                "check":check,"record_type":family,"record_id":id,"preparation_seconds":elapsed,
                "preparation_timings":{
                    "graph_seconds":self.graph_seconds,"references_seconds":self.references_seconds,
                    "cleanup_seconds":self.cleanup_seconds,"history_seconds":self.history_seconds
                }
            }),
        )
    }
}

pub fn import_blockers(prepared: &Prepared) -> Vec<&str> {
    match prepared {
        Prepared::New(plan) => plan.capture.import_ids(),
        Prepared::Resume => Vec::new(),
    }
}

fn history_members<'a>(
    records: &'a [Owned],
    capture: &'a capture::Inventory,
) -> Vec<(&'a str, &'a str)> {
    records
        .iter()
        .map(|row| (row.id.as_str(), row.family.as_str()))
        .chain(
            capture
                .records
                .iter()
                .map(|row| (row.id.as_str(), row.record_type())),
        )
        .chain(
            capture
                .removed_attachment_ids()
                .into_iter()
                .map(|id| (id, "attachment")),
        )
        .collect()
}

async fn prepare(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    auth: &Admission,
    command_id: &str,
) -> Result<Plan, Fault> {
    let start = Instant::now();
    let round = round(db, project, args).await?;
    exact_revision(args, &round)?;
    if !matches!(
        round.body["state"].as_str(),
        Some("closed" | "canceled" | "archived")
    ) {
        return Err(rule("MEDIA_ROUND_NOT_CLOSED"));
    }
    let id = round.id();
    let owned = records(db, project, id, None).await?;
    let ids = owned.iter().map(|row| row.id.as_str()).collect::<Vec<_>>();
    let capture = capture::inventory(db, project, id, &ids).await?;
    capture::check_attachments(&capture)?;
    let graph_bytes = owned
        .iter()
        .map(|row| row.bytes)
        .chain(capture.records.iter().map(|row| row.bytes))
        .chain(capture.attachments.iter().map(|row| row.bytes))
        .sum::<i64>();
    if owned.len() + capture.records.len() + capture.attachments.len() > MAX_ROWS as usize
        || graph_bytes > MAX_TOTAL_BYTES
    {
        return Err(rule("CLEANUP_INVENTORY_LIMIT"));
    }
    let import_ids = capture.import_ids();
    let import_pending = capture::waiting_import(db, project, &import_ids).await?;
    let reference_scope = ReferenceScope::new(ids, &capture);

    let graph_seconds = start.elapsed().as_secs_f64();
    let start = Instant::now();
    references(db, project, id, &reference_scope, None, None).await?;
    let references_seconds = start.elapsed().as_secs_f64();
    let start = Instant::now();
    let files = files(db, project, &reference_scope.media, &capture).await?;
    let cleanup_seconds = start.elapsed().as_secs_f64();
    let start = Instant::now();
    let history = history::plan(
        db,
        project,
        &history_members(&owned, &capture),
        &auth.principal,
        command_id,
        &import_ids,
    )
    .await?;
    Ok(Plan {
        round_id: id.into(),
        revision: round.revision(),
        owned,
        capture,
        import_pending,
        files,
        history,
        graph_seconds,
        references_seconds,
        cleanup_seconds,
        history_seconds: start.elapsed().as_secs_f64(),
    })
}

/// Keep the typed identities and storage order until every owned media row has
/// dropped its outgoing edges. Immutable evidence is retired, never edited.
async fn strip_records(db: &mut PgConnection, project: &str, rows: &[Owned]) -> Result<(), Fault> {
    let ids = rows.iter().map(|row| row.id.as_str()).collect::<Vec<_>>();
    let shells: Value = sqlx::query_scalar(
        "WITH retired AS (
            DELETE FROM checklist.media_records WHERE project_id=$1 AND id=ANY($2)
            RETURNING id,revision,family,storage_order
         ) SELECT jsonb_agg(to_jsonb(retired)) FROM retired",
    )
    .bind(project)
    .bind(&ids)
    .fetch_one(&mut *db)
    .await?;
    let inserted = sqlx::query(
        "INSERT INTO checklist.media_records(id,project_id,revision,family,storage_order,state,details)
         SELECT id,$1,revision,family,storage_order,'deleting','{}'
         FROM jsonb_to_recordset($2::jsonb) AS shell(id text,revision bigint,family text,storage_order bigint)",
    )
    .bind(project)
    .bind(shells)
    .execute(&mut *db)
    .await?;
    if inserted.rows_affected() != rows.len() as u64 {
        return Err(Error::Conflict.into());
    }
    let payloads = rows
        .iter()
        .filter_map(|row| row.payload_id)
        .collect::<Vec<_>>();
    history::discard_unreferenced_payloads(db, &payloads).await
}

pub async fn lock_graph(db: &mut PgConnection, project: &str) -> Result<(), Error> {
    let ready: bool = sqlx::query_scalar(
        "SELECT index_ready FROM checklist.epic_reference_fence WHERE singleton FOR UPDATE",
    )
    .fetch_one(&mut *db)
    .await?;
    if !ready {
        return Err(Error::RetentionUnproved);
    }
    lock_project_work(db, project).await
}

async fn fence(
    db: &mut PgConnection,
    project: &str,
    plan: &Plan,
    elapsed: f64,
) -> Result<(), Fault> {
    let id = &plan.round_id;
    let media = plan
        .owned
        .iter()
        .map(|row| row.id.as_str())
        .collect::<Vec<_>>();
    let selection = ReferenceScope::new(media, &plan.capture);
    let changed = |check| plan.changed(check, media::ROUND, id, elapsed);
    if sqlx::query_as::<_, (i64, String)>(
        "SELECT revision::bigint,state FROM checklist.media_records WHERE project_id=$1 AND id=$2 AND family='media_round'",
    ).bind(project).bind(id).fetch_optional(&mut *db).await?.is_none_or(|(rev, state)| {
        rev != plan.revision || !matches!(state.as_str(), "closed" | "canceled" | "archived")
    }) {
        return Err(changed("round"));
    }
    if records(db, project, id, None).await? != plan.owned
        || capture::inventory(db, project, id, &selection.media).await? != plan.capture
    {
        return Err(changed("owned_graph"));
    }
    if let Err(error) = references(db, project, id, &selection, None, None).await {
        return Err(match error {
            Fault::Rule("MEDIA_ROUND_REFERENCED", data) => plan.changed(
                "changed_reference",
                data["record_type"].as_str().unwrap_or(media::ROUND),
                data["record_id"].as_str().unwrap_or(id),
                elapsed,
            ),
            Fault::Rule("MEDIA_OWNER_REQUEST_PENDING", _) => changed("owner_request"),
            error => error,
        });
    }
    if files(db, project, &selection.media, &plan.capture).await? != plan.files {
        return Err(changed("object_inventory"));
    }
    Ok(())
}

async fn remove_records(db: &mut PgConnection, project: &str, rows: &[Owned]) -> Result<(), Fault> {
    let ids = rows.iter().map(|row| row.id.as_str()).collect::<Vec<_>>();
    sqlx::query("DELETE FROM checklist.object_references
        WHERE project_id=$1 AND ref_id=ANY($2) AND ref_kind IN ('media_item_target','media_intake_row','media_candidate')")
        .bind(project).bind(&ids).execute(&mut *db).await?;
    let changed =
        sqlx::query("DELETE FROM checklist.media_records WHERE project_id=$1 AND id=ANY($2)")
            .bind(project)
            .bind(&ids)
            .execute(&mut *db)
            .await?;
    if changed.rows_affected() != rows.len() as u64 {
        return Err(Error::Conflict.into());
    }
    let payloads = rows
        .iter()
        .filter_map(|row| row.payload_id)
        .collect::<Vec<_>>();
    history::discard_unreferenced_payloads(db, &payloads).await
}

async fn tombstone(db: &mut PgConnection, project: &str, id: &str) -> Result<(), Fault> {
    let payload: Option<Uuid> = sqlx::query_scalar(
        "SELECT payload_id FROM checklist.media_records WHERE project_id=$1 AND id=$2 AND family='media_round'",
    ).bind(project).bind(id).fetch_one(&mut *db).await?;
    sqlx::query("UPDATE checklist.media_records SET state='tombstone',revision=1,type_id=NULL,round_id=NULL,
        item_id=NULL,task_id=NULL,origin=NULL,owner_proof_id=NULL,authored_at=NULL,details='{}',payload_id=NULL
        WHERE project_id=$1 AND id=$2 AND family='media_round'")
        .bind(project).bind(id).execute(&mut *db).await?;
    if let Some(payload) = payload {
        history::discard_unreferenced_payloads(db, &[payload]).await?;
    }
    Ok(())
}

fn metadata(
    project: &str,
    auth: &Admission,
    args: &Value,
    plan: &Plan,
    receipt: &str,
    elapsed: f64,
) -> Value {
    let id = &plan.round_id;
    let mut counts = BTreeMap::new();
    for record in &plan.owned {
        *counts.entry(record.family.as_str()).or_insert(0u64) += 1;
    }
    let mut meta = actor(auth);
    for record in &plan.capture.records {
        *counts.entry(record.record_type()).or_insert(0u64) += 1;
    }
    for _ in plan
        .capture
        .attachments
        .iter()
        .filter(|row| row.task_id.is_none() && !row.borrowed)
    {
        *counts.entry("attachment").or_insert(0u64) += 1;
    }
    meta["deleted"] = json!(true);
    meta["project_id"] = json!(project);
    meta["round_id"] = json!(id);
    meta["reason"] = json!(args["reason"].as_str().unwrap_or("").trim());
    meta["byte_deletion_receipt_id"] = json!(receipt);
    meta["counts"] = json!(counts);
    meta["preparation_seconds"] = json!(elapsed);
    meta["preparation_timings"] = json!({
        "graph_seconds":plan.graph_seconds,"references_seconds":plan.references_seconds,
        "cleanup_seconds":plan.cleanup_seconds,"history_seconds":plan.history_seconds
    });
    meta
}

async fn start_cleanup(db: &mut PgConnection, project: &str, receipt: &str) -> Result<(), Fault> {
    sqlx::query(
        "INSERT INTO checklist.worker_jobs(id,kind,dedupe_key,project_id,target_id,state,available_at)
         VALUES($1,'retention_bytes',$2,$3,$2,'ready',clock_timestamp())",
    ).bind(Uuid::new_v4()).bind(receipt).bind(project).execute(db).await?;
    Ok(())
}

pub async fn step(
    db: &mut PgConnection,
    context: &journal::Context<'_>,
    prepared: &Prepared,
) -> Result<Step, Fault> {
    journal::advance(db, context, prepared).await
}

pub use journal::project_deletion_result;
pub use journal::{Context, finalize};

fn runnable(reason: Option<&str>) -> bool {
    matches!(reason, None | Some("backup_required" | "reader_hold"))
}

fn status(reason: &str) -> &'static str {
    if runnable(Some(reason)) || reason == "pending_cleanup" {
        "held"
    } else {
        "kept"
    }
}

fn cleanup_state(count: usize, pending: usize, state: &str) -> &'static str {
    if state == "queued" || state == "running" || (pending > 0 && count > 0) {
        "pending"
    } else {
        "completed"
    }
}

fn projection(representation: &str, status: &str, reason: &str) -> Value {
    json!({"representation":representation,"status":status,"reason":reason,"reasons":[reason]})
}

async fn store_items(
    db: &mut PgConnection,
    project: &str,
    id: &str,
    generation: &str,
    offset: i64,
    items: &[Descriptor],
) -> Result<(), Fault> {
    sqlx::query("INSERT INTO checklist.storage_job_descriptor_pages(project_id,job_id,page_id,page_generation,first_item,item_count)
            VALUES($1,$2,$3,$4,$5,$6)")
            .bind(project).bind(id).bind(Uuid::new_v4().to_string()).bind(generation).bind(offset)
            .bind(items.len() as i32).execute(&mut *db).await?;
    let documents = items
        .iter()
        .map(|object| {
            let descriptor = CleanupTarget {
                object_id: object.object_id,
                revision: object.revision,
                size: object.size,
                sha256: object.sha256.clone(),
                kind: object.kind.clone(),
                attachment_id: None,
                attachment_revision: None,
                reason: object.reason.clone(),
            };
            let mut row = serde_json::to_value(descriptor).expect("serializable descriptor");
            row["representation"] = json!(object.representation);
            row["initial_reason"] = json!(object.reason);
            row["pending"] = json!(runnable(object.reason.as_deref()));
            row
        })
        .collect::<Vec<_>>();
    sqlx::query(
            "INSERT INTO checklist.storage_job_items(job_id,section,ordinal,object_id,state,reason,size,sha256,descriptor)
             SELECT $1,'files',$3+ordinal-1,(doc->>'object_id')::uuid,
                CASE WHEN (doc->>'pending')::boolean THEN 'pending' ELSE 'retained' END,
                doc->>'reason',(doc->>'size')::bigint,decode(doc->>'sha256','hex'),doc
             FROM jsonb_array_elements($2::jsonb) WITH ORDINALITY AS item(doc,ordinal)",
        ).bind(id).bind(json!(documents)).bind(offset).execute(&mut *db).await?;
    Ok(())
}

pub async fn prepare_deletion(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    auth: &Admission,
    command: &str,
) -> Result<Prepared, Fault> {
    if journal::resume_requested(db, project, args).await? {
        return Ok(Prepared::Resume);
    }
    let plan = prepare(db, project, args, auth, command).await?;
    Ok(Prepared::New(Box::new(plan)))
}
