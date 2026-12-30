//! Immutable batch selection and transaction-local continuation. The caller owns
//! command admission, durable token redaction, commit and event publication.
mod input;
pub use input::{Context, apply};
mod actor;
use actor::borrowed;
mod continuation;
mod frozen;
mod projection;
mod support;

use checklist_domain::authority::VerifiedFiles;
use checklist_store_admission::TransactionWork;
use checklist_store_authority::{self as authority, Subject};
use checklist_store_core::Error;
use checklist_store_projects::{Fault, ReadError, id, new_id, revision, string};
use checklist_store_review_mutations::review::{self, actor};
use checklist_store_tickets as tickets;
use serde_json::{Value, json};
use sqlx::{Acquire, PgConnection};
use std::{collections::BTreeSet, future::Future, pin::Pin};

pub use support::{redact_claims, replay_claims, source_selections};
use support::{
    context, event, fault, integer, load, members, merge, not_discarded, publication_error,
    push_unique_task, related, unique_tasks,
};

type Result<T> = std::result::Result<T, Fault>;
type BoxWork<'a> = Pin<Box<dyn Future<Output = Result<TransactionWork<Value>>> + Send + 'a>>;

/// Bound to the transaction which discovered and acquired its complete fences.
pub struct Prepared {
    project: String,
    method: String,
    input: Value,
    tasks: Vec<String>,
    authority: Vec<authority::Prepared>,
    archives: review::Archives,
}

impl Prepared {
    pub fn with_archives(mut self, archives: review::Archives) -> Self {
        self.archives = archives;
        self
    }
}

pub async fn prepare(
    db: &mut PgConnection,
    project: &str,
    method: &str,
    args: &Value,
) -> std::result::Result<Prepared, ReadError> {
    prepare_with_files(db, project, method, args, &[]).await
}

/// Proofs are broker-owned values, in the frozen member order. JSON cannot mint
/// canonical paths or the permission to share an implementation reservation.
pub async fn prepare_with_files(
    db: &mut PgConnection,
    project: &str,
    method: &str,
    args: &Value,
    files: &[Option<&VerifiedFiles>],
) -> std::result::Result<Prepared, ReadError> {
    let mut discovery = db.begin().await?;
    match prepare_inner(&mut discovery, project, method, args, files).await {
        Ok(prepared) => {
            discovery.commit().await?;
            Ok(prepared)
        }
        Err(error) => {
            discovery.rollback().await?;
            Err(publication_error(method, error))
        }
    }
}

async fn collect_batch_tasks(
    db: &mut PgConnection,
    project: &str,
    method: &str,
    args: &Value,
) -> Result<(Vec<String>, usize)> {
    let loaded;
    let raw = if method == "batch_prepare" {
        members(&args["tasks"])?.as_slice()
    } else {
        loaded = load(db, project, id(&args["batch_id"])?).await?;
        loaded["members"].as_array().ok_or(Error::Conflict)?
    };
    let mut tasks: Vec<String> = raw
        .iter()
        .map(|m| Ok(id(&m["task_id"])?.to_owned()))
        .collect::<Result<_>>()?;
    let frozen_count = tasks.len();
    if method != "batch_prepare" {
        let extra: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT task_id::text FROM checklist.attempts
             WHERE project_id=$1 AND details->>'batch_id'=$2 AND state='active' ORDER BY task_id",
        )
        .bind(project)
        .bind(id(&args["batch_id"])?)
        .fetch_all(&mut *db)
        .await?;
        for task in extra {
            push_unique_task(&mut tasks, task);
        }
    }
    Ok((tasks, frozen_count))
}

async fn prepare_inner(
    db: &mut PgConnection,
    project: &str,
    method: &str,
    args: &Value,
    files: &[Option<&VerifiedFiles>],
) -> Result<Prepared> {
    let (tasks, frozen_count) = collect_batch_tasks(db, project, method, args).await?;
    if !files.is_empty() && files.len() != frozen_count {
        return Err(Fault::code("FILE_ACCESS_REQUIRED"));
    }
    let selectors: Vec<Value> = tasks.iter().map(|task| json!({"task_id": task})).collect();
    if method == "batch_review_record" {
        review::lock_tasks(db, project, &tasks, true).await?;
    }
    let selected: Vec<_> = selectors
        .iter()
        .enumerate()
        .map(|(n, args)| (args, files.get(n).copied().flatten()))
        .collect();
    let authority = authority::prepare_frozen_batch(db, project, &selected)
        .await
        .map_err(fault)?;
    Ok(Prepared {
        project: project.into(),
        method: method.into(),
        input: args.clone(),
        tasks,
        authority,
        archives: review::Archives::default(),
    })
}

/// Assembled callers supply their DirectionProof<'_> to validate sealed direction cursors.
pub async fn apply_with_context(
    db: &mut PgConnection,
    prep: &Prepared,
    method: &str,
    args: &Value,
    subject: Subject<'_>,
    ctx: Context<'_>,
) -> std::result::Result<TransactionWork<Value>, ReadError> {
    if prep.method != method || prep.input != *args {
        return Err(Fault::code("INVALID_INPUT").into());
    }
    let mut sp = db.begin().await?;
    let f: BoxWork<'_> = Box::pin(apply_inner(&mut sp, prep, method, args, &subject, ctx));
    match f.await {
        Ok(work) => {
            sp.commit().await?;
            Ok(work)
        }
        Err(error) => {
            sp.rollback().await?;
            Err(publication_error(method, error))
        }
    }
}

async fn apply_inner(
    db: &mut PgConnection,
    prepared: &Prepared,
    method: &str,
    args: &Value,
    subject: &Subject<'_>,
    context: Context<'_>,
) -> Result<TransactionWork<Value>> {
    review::authorize(db, &prepared.project, subject).await?;
    if method == "batch_prepare" {
        return frozen::create(db, prepared, args, subject, context.files).await;
    }
    let batch = load(db, &prepared.project, id(&args["batch_id"])?).await?;
    if method != "batch_release" {
        revision(args, integer(&batch["revision"])?)?;
    }
    dispatch_existing_batch(db, prepared, &batch, (method, args), subject, context).await
}

async fn dispatch_existing_batch(
    db: &mut PgConnection,
    prepared: &Prepared,
    batch: &Value,
    (method, args): (&str, &Value),
    subject: &Subject<'_>,
    context: Context<'_>,
) -> Result<TransactionWork<Value>> {
    let Context { files, direction: store } = context;
    match method {
        "batch_claim" => frozen::claim(db, prepared, batch, args, subject, files).await,
        "batch_discard" => frozen::discard(db, prepared, batch, args, subject).await,
        "batch_submit" | "batch_review_record" | "batch_release" => {
            let work = continuation::WorkContext { subject, store };
            continuation::work(db, prepared, batch, method, args, work).await
        }
        "batch_complete_passing" => {
            continuation::complete(db, prepared, batch, args, subject, store).await
        }
        "batch_retriage_remaining" => {
            continuation::retriage(db, prepared, batch, args, subject).await
        }
        _ => Err(Fault::code("UNSUPPORTED_METHOD")),
    }
}

pub async fn read(
    db: &mut PgConnection,
    project: &str,
    method: &str,
    args: &Value,
    subject: Subject<'_>,
) -> std::result::Result<Value, ReadError> {
    read_with_archives(db, project, method, args, subject, &review::Archives::default()).await
}

pub async fn read_with_archives(
    db: &mut PgConnection,
    project: &str,
    method: &str,
    args: &Value,
    subject: Subject<'_>,
    archives: &review::Archives,
) -> std::result::Result<Value, ReadError> {
    review::authorize(db, project, &subject).await?;
    if method == "review_batch_inputs" {
        return Ok(projection::inputs(db, project, args, &subject, archives).await?);
    }
    Ok(projection::read(db, project, method, args).await?)
}

pub async fn owner_projection(
    db: &mut PgConnection,
    project: &str,
    method: &str,
    args: &Value,
) -> std::result::Result<Value, ReadError> {
    if !matches!(method, "batch_list" | "batch_get") {
        return Err(Error::Unauthorized.into());
    }
    Ok(projection::read(db, project, method, args).await?)
}
