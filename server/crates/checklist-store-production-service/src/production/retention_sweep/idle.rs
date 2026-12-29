use super::{IdleCursor, RetentionSweep, scan_due_tickets, scan_due_tickets_loaded};
use checklist_store_core::{Error, Lane, Primary};
use checklist_store_operations::maintenance::{Sweep, load_sweep_record, project_page, save_sweep};
use checklist_store_records_service::retention_records::{
    PreviewCheck, ProjectRetentionProbe, finish_preview_check, probe_project_retention,
    retire_cleanup_previews,
};
use checklist_store_retention::retention_records::DueTicket;
use std::time::{Duration, Instant};

const EMPTY_PROJECT_BATCH: i64 = 128;
const EMPTY_SWEEP_BUDGET: Duration = Duration::from_secs(2);

enum IdleProbeResult {
    Idle(IdleCursor),
    DueTickets(String, Vec<DueTicket>),
    Previews(String, PreviewCheck),
}

pub(in crate::production) async fn retention_scan_turn_inner(
    primary: &Primary,
    sweep: &RetentionSweep,
) -> Result<(), Error> {
    let (mut read, _) = primary.begin(Lane::Snapshot).await?;
    let record = load_sweep_record(&mut read).await?;
    if record.sweep.is_mid_project() {
        read.commit().await?;
        sweep
            .set_idle_cursor(record.revision, IdleCursor::Unset)
            .await;
        return run_mid_project_turn(primary, sweep, record.sweep).await;
    }
    let start = sweep
        .idle_start(record.revision, record.sweep.project.as_deref())
        .await;
    let probe = probe_idle_projects(&mut read, start).await?;
    read.commit().await?;
    apply_idle_probe(primary, sweep, record.revision, probe).await
}

async fn run_mid_project_turn(
    primary: &Primary,
    sweep: &RetentionSweep,
    mut next: Sweep,
) -> Result<(), Error> {
    let Some(project) = next.project.clone() else {
        return Ok(());
    };
    let (finished_project, failure) = if !next.tickets_complete {
        (
            false,
            scan_due_tickets(primary, sweep, &project, &mut next).await?,
        )
    } else {
        let outcome = retire_cleanup_previews(primary, &project, next.preview.as_deref()).await;
        super::super::retention::settle_previews(&mut next, outcome.map(|(_, cursor)| cursor))
    };
    persist_sweep(
        primary,
        sweep,
        next,
        finished_project.then_some(project.as_str()),
    )
    .await?;
    failure.map_or(Ok(()), Err)
}

async fn fetch_candidate_projects(
    db: &mut sqlx::PgConnection,
    (start, inclusive): (Option<String>, bool),
) -> Result<Vec<String>, Error> {
    let projects = project_page(&mut *db, start.as_deref(), inclusive, EMPTY_PROJECT_BATCH).await?;
    if !projects.is_empty() || start.is_none() {
        return Ok(projects);
    }
    project_page(db, None, false, EMPTY_PROJECT_BATCH).await
}

async fn probe_idle_projects(
    db: &mut sqlx::PgConnection,
    cursor: (Option<String>, bool),
) -> Result<IdleProbeResult, Error> {
    let projects = fetch_candidate_projects(&mut *db, cursor).await?;
    if projects.is_empty() {
        return Ok(IdleProbeResult::Idle(IdleCursor::FromStart));
    }
    let started = Instant::now();
    let mut last_checked = None;
    let mut completed_page = true;
    for (idx, project) in projects.iter().enumerate() {
        if idx > 0 && started.elapsed() >= EMPTY_SWEEP_BUDGET {
            completed_page = false;
            break;
        }
        match probe_project_retention(&mut *db, project).await? {
            ProjectRetentionProbe::Empty => last_checked = Some(project.clone()),
            ProjectRetentionProbe::DueTickets(due) => {
                return Ok(IdleProbeResult::DueTickets(project.clone(), due));
            }
            ProjectRetentionProbe::Previews(check) => {
                return Ok(IdleProbeResult::Previews(project.clone(), check));
            }
        }
    }
    Ok(IdleProbeResult::Idle(next_idle_cursor(
        completed_page,
        projects.len(),
        last_checked,
    )))
}

fn next_idle_cursor(completed_page: bool, count: usize, last: Option<String>) -> IdleCursor {
    if completed_page && (count as i64) < EMPTY_PROJECT_BATCH {
        return IdleCursor::FromStart;
    }
    last.map_or(IdleCursor::FromStart, IdleCursor::After)
}

async fn apply_idle_probe(
    primary: &Primary,
    sweep: &RetentionSweep,
    persisted_revision: Option<i64>,
    probe: IdleProbeResult,
) -> Result<(), Error> {
    match probe {
        IdleProbeResult::Idle(cursor) => {
            sweep.set_idle_cursor(persisted_revision, cursor).await;
            Ok(())
        }
        IdleProbeResult::DueTickets(project, due) => {
            let mut next = Sweep {
                project: Some(project.clone()),
                ..Sweep::default()
            };
            let failure = scan_due_tickets_loaded(primary, sweep, &project, &mut next, due).await?;
            persist_sweep(primary, sweep, next, None).await?;
            failure.map_or(Ok(()), Err)
        }
        IdleProbeResult::Previews(project, check) => {
            let mut next = Sweep {
                project: Some(project.clone()),
                tickets_complete: true,
                ..Sweep::default()
            };
            let outcome = finish_preview_check(primary, &project, None, check).await;
            let (finished, failure) = super::super::retention::settle_previews(
                &mut next,
                outcome.map(|(_, cursor)| cursor),
            );
            persist_sweep(primary, sweep, next, finished.then_some(project.as_str())).await?;
            failure.map_or(Ok(()), Err)
        }
    }
}

async fn persist_sweep(
    primary: &Primary,
    sweep: &RetentionSweep,
    next: Sweep,
    finished_project: Option<&str>,
) -> Result<(), Error> {
    let (mut write, _) = primary.begin(Lane::Write).await?;
    let revision = save_sweep(&mut write, next, finished_project).await?;
    write.commit().await?;
    sweep
        .set_idle_cursor(Some(revision), IdleCursor::Unset)
        .await;
    Ok(())
}
