use super::{Fault, Plan, ReceiptScan, rule};
use checklist_store_media_authoring::Admission;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

mod finalization;
mod preparation;
mod removal;
mod storage;

pub use finalization::{finalize, project_deletion_result};
use finalization::{recheck_references, retire_late_history};
use storage::{decode, insert_head, save_cursor};

const PAGE: usize = 64;

pub enum Prepared {
    New(Box<Plan>),
    Resume,
    Scanning,
}

pub enum Step {
    Committed,
    Refresh,
    Waiting(&'static str),
    Ready(Option<String>),
}

pub struct Context<'a> {
    pub project: &'a str,
    pub args: &'a Value,
    pub auth: &'a Admission,
    pub command: &'a str,
    pub operation: Uuid,
    pub elapsed: f64,
    pub receipts: &'a ReceiptScan,
}

impl Context<'_> {
    fn round(&self) -> Result<&str, Fault> {
        super::entity(&self.args["round_id"]).map_err(rule)
    }

    fn corpus(&self) -> (&str, &ReceiptScan) {
        (self.project, self.receipts)
    }

    fn own(&self) -> (&str, &str) {
        (&self.auth.principal, self.command)
    }
}

#[derive(Clone, Copy, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Reset,
    Recovery,
    Files,
    Records,
    Attachments,
    Captures,
    History,
    Retire,
    Visibility,
    Strip,
    Holds,
    Detach,
    CaptureTail,
    Remove,
    Publish,
}

#[derive(Deserialize, Serialize)]
struct Cursor {
    operation: Uuid,
    phase: Phase,
    offset: usize,
}

impl Cursor {
    fn next(&mut self, phase: Phase) {
        self.phase = phase;
        self.offset = 0;
    }
}

#[derive(sqlx::FromRow)]
struct Job {
    id: String,
    round: String,
    state: String,
    details: Value,
    summary: Value,
    generation: Option<String>,
    item_count: i64,
    processed_count: i64,
}

async fn head(db: &mut PgConnection, project: &str, round: &str) -> Result<Option<Job>, Fault> {
    Ok(sqlx::query_as(
        "SELECT id::text,media_round_id::text AS round,state,details::jsonb,summary::jsonb,
                descriptor_page_generation::text AS generation,item_count,processed_count
         FROM checklist.storage_jobs WHERE project_id=$1 AND media_round_id=$2 AND cause='media_round_delete'
           AND state IN ('preparing','deleting')",
    )
    .bind(project).bind(round).fetch_optional(db).await?)
}

pub(super) async fn resume_requested(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
) -> Result<Option<String>, Fault> {
    let round = super::entity(&args["round_id"]).map_err(rule)?;
    if let Some(job) = head(db, project, round).await?
        && job.state == "deleting"
    {
        if job.details["expected_revision"] != args["expected_revision"] {
            return Err(Fault::Rule(
                "REVISION_CONFLICT",
                json!({
                    "current_revision":job.details["expected_revision"]
                }),
            ));
        }
        return Ok(Some(job.id));
    }
    Ok(None)
}

async fn wait_for_earlier_head(
    db: &mut PgConnection,
    context: &Context<'_>,
    job: Option<&Job>,
) -> Result<bool, Fault> {
    if job.is_none_or(|job| job.summary["operation"] != json!(context.operation)) {
        return earlier_operation(db, context).await;
    }
    Ok(false)
}

async fn prepare_step_job(
    db: &mut PgConnection,
    context: &Context<'_>,
    prepared: &Prepared,
) -> Result<Result<(Job, Cursor), Step>, Fault> {
    let job = head(db, context.project, context.round()?).await?;
    if wait_for_earlier_head(db, context, job.as_ref()).await? {
        return Ok(Err(Step::Waiting("media_deletion_project_head")));
    }
    let Some(job) = job else {
        return Ok(Err(start(db, context, prepared).await?));
    };
    let mut cursor: Cursor = decode(job.summary.clone())?;
    if cursor.operation != context.operation
        && let Some(step) = rebind(db, context, &job, &mut cursor).await?
    {
        return Ok(Err(step));
    }
    Ok(Ok((job, cursor)))
}

pub(super) async fn advance(
    db: &mut PgConnection,
    context: &Context<'_>,
    prepared: &Prepared,
) -> Result<Step, Fault> {
    let (mut job, mut cursor) = match prepare_step_job(db, context, prepared).await? {
        Ok(ready) => ready,
        Err(step) => return Ok(step),
    };
    if let Some(step) = advance_phase(db, context, &mut job, &mut cursor, prepared).await? {
        return Ok(step);
    }
    save_cursor(db, &job.id, &cursor).await?;
    Ok(Step::Committed)
}

async fn advance_phase(
    db: &mut PgConnection,
    context: &Context<'_>,
    job: &mut Job,
    cursor: &mut Cursor,
    prepared: &Prepared,
) -> Result<Option<Step>, Fault> {
    if preparation::handles(cursor.phase) {
        let plan = match prepared {
            Prepared::New(plan) => Some(plan.as_ref()),
            Prepared::Resume | Prepared::Scanning => None,
        };
        return preparation::advance(db, context, job, cursor, plan).await;
    }
    if cursor.phase == Phase::Publish {
        return advance_publish_phase(db, context, job, cursor).await;
    }
    match cursor.phase {
        Phase::Strip => removal::strip(db, context, job, cursor).await?,
        Phase::Holds | Phase::CaptureTail => removal::captures(db, context, job, cursor).await?,
        Phase::Detach => removal::detach(db, context, job, cursor).await?,
        Phase::Remove => removal::remove(db, context, job, cursor).await?,
        _ => unreachable!("preparation and publish phases handled above"),
    }
    Ok(None)
}

async fn advance_publish_phase(
    db: &mut PgConnection,
    context: &Context<'_>,
    job: &Job,
    cursor: &Cursor,
) -> Result<Option<Step>, Fault> {
    if retire_late_history(db, context, job).await? {
        return Ok(Some(Step::Committed));
    }
    save_cursor(db, &job.id, cursor).await?;
    Ok(Some(Step::Ready(Some(job.id.clone()))))
}

async fn earlier_operation(db: &mut PgConnection, context: &Context<'_>) -> Result<bool, Fault> {
    let earlier = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.operations h CROSS JOIN checklist.operations active
             WHERE active.id=$1 AND h.project_id=$2 AND h.method='media_round_delete'
               AND h.state IN ('queued','running') AND ROW(h.created_at,h.id)<ROW(active.created_at,active.id))",
    ).bind(context.operation).bind(context.project).fetch_one(db).await?;
    Ok(earlier)
}

async fn start(
    db: &mut PgConnection,
    context: &Context<'_>,
    prepared: &Prepared,
) -> Result<Step, Fault> {
    let Prepared::New(plan) = prepared else {
        return Err(rule("NOT_FOUND"));
    };
    if context.auth.owner && small(plan) {
        return Ok(Step::Ready(None));
    }
    insert_head(db, context, plan).await?;
    Ok(Step::Committed)
}

async fn rebind(
    db: &mut PgConnection,
    context: &Context<'_>,
    job: &Job,
    cursor: &mut Cursor,
) -> Result<Option<Step>, Fault> {
    let running: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.operations WHERE id=$1 AND state='running')",
    )
    .bind(cursor.operation)
    .fetch_one(&mut *db)
    .await?;
    if running {
        return Ok(Some(Step::Waiting("media_deletion_project_head")));
    }
    if job.state == "preparing" {
        cursor.next(Phase::Reset);
    } else {
        if retire_late_history(db, context, job).await? {
            return Ok(Some(Step::Committed));
        }
        recheck_references(db, context, job, None).await?;
    }
    cursor.operation = context.operation;
    Ok(None)
}

fn small(plan: &Plan) -> bool {
    !plan.import_pending
        && plan.owned.len() + plan.capture.records.len() + plan.capture.attachments.len() <= PAGE
        && plan.files.len() <= PAGE
        && plan.history.len() <= PAGE
        && plan.history.fits_pass()
}
