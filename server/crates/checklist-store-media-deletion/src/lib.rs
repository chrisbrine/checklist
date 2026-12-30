pub mod helpers;

use checklist_domain::media_decisions::entity;
use checklist_store_core::{Error, lock_project_work};
use checklist_store_media_authoring::{self as media, Fault};
use checklist_store_retention_effects::{ReceiptScan, advance_removal};
use helpers::{exact_revision, round, rule};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::time::Instant;
use uuid::Uuid;

mod capture;
mod cleanup;
mod history;
mod inventory;
mod journal;
mod projection;
mod search;

use cleanup::{
    cleanup_state, metadata, projection, remove_records, runnable, start_cleanup, status,
    store_items, strip_records, tombstone,
};
pub use history::check_deletion_projection;
use inventory::{ReferenceScope, files, files_changed, records, referenced, references};
pub use journal::{Context, Prepared, Step, finalize, project_deletion_result};
pub use projection::{read, recheck_round_item};
pub use search::prepare_deletion;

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
        Prepared::Resume | Prepared::Scanning => Vec::new(),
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

async fn load_deletable_round(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
) -> Result<(String, i64), Fault> {
    let round = round(db, project, args).await?;
    exact_revision(args, &round)?;
    if !matches!(
        round.body["state"].as_str(),
        Some("closed" | "canceled" | "archived")
    ) {
        return Err(rule("MEDIA_ROUND_NOT_CLOSED"));
    }
    Ok((round.id().to_owned(), round.revision()))
}

async fn prepare(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    own: (&str, &str),
    receipts: &mut ReceiptScan,
) -> Result<Option<Plan>, Fault> {
    let start = Instant::now();
    let (round_id, revision) = load_deletable_round(db, project, args).await?;
    let owned = records(db, project, &round_id, None).await?;
    let ids = owned.iter().map(|row| row.id.as_str()).collect::<Vec<_>>();
    let capture = capture::inventory(db, project, &round_id, &ids).await?;
    capture::check_attachments(&capture)?;
    search::check_size(&owned, &capture)?;
    let import_ids = capture.import_ids();
    let import_pending = capture::waiting_import(db, project, &import_ids).await?;
    let reference_scope = ReferenceScope::new(ids, &capture);

    let graph_seconds = start.elapsed().as_secs_f64();
    let start = Instant::now();
    references(db, project, &round_id, &reference_scope, None, None).await?;
    let references_seconds = start.elapsed().as_secs_f64();
    let start = Instant::now();
    let files = files(db, project, &reference_scope.media, &capture).await?;
    let cleanup_seconds = start.elapsed().as_secs_f64();
    let start = Instant::now();
    let members = history_members(&owned, &capture);
    let Some(history) = search::history(db, (project, receipts), &members, own, &import_ids).await?
    else {
        return Ok(None);
    };
    Ok(Some(Plan {
        round_id,
        revision,
        owned,
        capture,
        import_pending,
        files,
        history,
        graph_seconds,
        references_seconds,
        cleanup_seconds,
        history_seconds: start.elapsed().as_secs_f64(),
    }))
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

async fn check_round_head(
    db: &mut PgConnection,
    project: &str,
    plan: &Plan,
    elapsed: f64,
) -> Result<(), Fault> {
    let row: Option<(i64, String)> = sqlx::query_as(
        "SELECT revision::bigint,state FROM checklist.media_records WHERE project_id=$1 AND id=$2 AND family='media_round'",
    )
    .bind(project)
    .bind(&plan.round_id)
    .fetch_optional(&mut *db)
    .await?;
    let ok = row.is_some_and(|(rev, state)| {
        rev == plan.revision && matches!(state.as_str(), "closed" | "canceled" | "archived")
    });
    if !ok {
        return Err(plan.changed("round", media::ROUND, &plan.round_id, elapsed));
    }
    Ok(())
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
    check_round_head(db, project, plan, elapsed).await?;
    if records(db, project, id, None).await? != plan.owned
        || capture::inventory(db, project, id, &selection.media).await? != plan.capture
    {
        return Err(changed("owned_graph"));
    }
    if let Err(error) = references(db, project, id, &selection, None, None).await {
        return Err(map_fence_ref_error(plan, error, elapsed));
    }
    if files_changed(db, project, &selection.media, plan).await? {
        return Err(changed("object_inventory"));
    }
    Ok(())
}

fn map_fence_ref_error(plan: &Plan, error: Fault, elapsed: f64) -> Fault {
    match error {
        Fault::Rule("MEDIA_ROUND_REFERENCED", data) => plan.changed(
            "changed_reference",
            data["record_type"].as_str().unwrap_or(media::ROUND),
            data["record_id"].as_str().unwrap_or(&plan.round_id),
            elapsed,
        ),
        Fault::Rule("MEDIA_OWNER_REQUEST_PENDING", _) => {
            plan.changed("owner_request", media::ROUND, &plan.round_id, elapsed)
        }
        error => error,
    }
}

pub async fn step(
    db: &mut PgConnection,
    context: &journal::Context<'_>,
    prepared: &Prepared,
) -> Result<Step, Fault> {
    journal::advance(db, context, prepared).await
}
