use super::state::{ActiveProjectScan, TicketChoice, classify_ticket, take_placeholder};
use super::{KeyBudget, Turn};
use crate::production::retention_lifecycle::{
    ClosedScan, PURGE_LIMIT, PrecheckedBatch, PurgeReceiptScan, ReadyPurgeTicket, TicketTarget,
    closed_turn, closed_turn_prepared, narrow_shared_overflow, precheck_purge_batch,
    prescan_shared_previews, purge_lookahead_tickets,
};
use checklist_store_core::Error;
use checklist_store_operations::maintenance::Sweep;
use checklist_store_retention::retention_records::DueTicket;
use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;

const LOOKAHEAD_SECS: i64 = 24 * 3600;
const LOOKAHEAD_FETCH: i64 = 256;
const BATCH_MAX_TICKETS: usize = 128;

pub(super) async fn build_scan(
    ctx: &Turn<'_>,
    turn_ready: &[ReadyPurgeTicket],
    max_keys: usize,
) -> Result<ActiveProjectScan, Error> {
    let after = &turn_ready.last().ok_or(Error::Conflict)?.task_id;
    let lookahead = purge_lookahead_tickets(
        ctx.primary,
        ctx.project,
        LOOKAHEAD_SECS,
        LOOKAHEAD_FETCH,
        after,
    )
    .await?;
    let existing: HashSet<&str> = turn_ready.iter().map(|t| t.task_id.as_str()).collect();
    let extra_ids: Vec<String> = lookahead
        .into_iter()
        .filter(|id| !existing.contains(id.as_str()))
        .collect();
    let mut targets = Vec::with_capacity(turn_ready.len() + extra_ids.len());
    let mut preview_targets = HashSet::new();
    let mut total_keys = 0_usize;
    for t in turn_ready {
        total_keys = total_keys.saturating_add(t.keys.len());
        preview_targets.extend(t.preview_targets.iter().cloned());
        targets.push(TicketTarget {
            task_id: t.task_id.clone(),
            keys: t.keys.clone(),
        });
    }
    let room = (
        BATCH_MAX_TICKETS.saturating_sub(targets.len()),
        max_keys.saturating_sub(total_keys),
    );
    append_lookahead_targets(ctx, &extra_ids, &mut targets, &mut preview_targets, room).await?;
    let previews = prescan_shared_previews(ctx.primary, preview_targets).await?;
    Ok(ActiveProjectScan {
        project: ctx.project.to_owned(),
        receipts: PurgeReceiptScan::new(ctx.project.to_owned(), targets, PURGE_LIMIT),
        previews,
        needs_catch_up: false,
    })
}

async fn append_lookahead_targets(
    ctx: &Turn<'_>,
    extra_ids: &[String],
    targets: &mut Vec<TicketTarget>,
    preview_targets: &mut HashSet<String>,
    (room_tickets, room_keys): (usize, usize),
) -> Result<(), Error> {
    if extra_ids.is_empty() || room_tickets == 0 || room_keys == 0 {
        return Ok(());
    }
    let budget = KeyBudget::Lookahead(room_keys);
    let Ok(extra) =
        precheck_purge_batch(ctx.primary, ctx.project, extra_ids, room_tickets, budget).await
    else {
        return Ok(());
    };
    for t in extra.ready {
        preview_targets.extend(t.preview_targets);
        targets.push(TicketTarget {
            task_id: t.task_id,
            keys: t.keys,
        });
    }
    Ok(())
}

pub(super) async fn settle_scan_error(
    ctx: &Turn<'_>,
    next: &mut Sweep,
    ticket_id: &str,
    keep_scan: Option<&mut ActiveProjectScan>,
    error: Error,
) -> Error {
    next.tickets_complete = false;
    match ctx
        .sweep
        .settle_ticket(ctx.project, next, ticket_id.to_owned(), Some(error))
        .await
    {
        ControlFlow::Break(err) => {
            if let Some(active) = keep_scan {
                active.needs_catch_up = true;
                ctx.sweep.store_scan(take_placeholder(active)).await;
            }
            err
        }
        ControlFlow::Continue(Some(err)) => err,
        ControlFlow::Continue(None) => Error::Conflict,
    }
}

pub(super) async fn run_no_scan(
    ctx: &Turn<'_>,
    next: &mut Sweep,
    turn_due: &[DueTicket],
    blocked: &HashSet<String>,
) -> Result<Option<Error>, Error> {
    match run_no_scan_prefix(ctx, next, turn_due, blocked).await {
        ControlFlow::Break(error) => Ok(Some(error)),
        ControlFlow::Continue(error) => Ok(error),
    }
}

pub(super) async fn run_no_scan_prefix(
    ctx: &Turn<'_>,
    next: &mut Sweep,
    turn_due: &[DueTicket],
    blocked: &HashSet<String>,
) -> ControlFlow<Error, Option<Error>> {
    let mut failure = None;
    for ticket in turn_due {
        if !ticket.done_evidence && !blocked.contains(&ticket.id) {
            next.tickets_complete = false;
            break;
        }
        let outcome = run_one_no_scan(ctx, ticket, blocked).await;
        match ctx
            .sweep
            .settle_ticket(ctx.project, next, ticket.id.clone(), outcome)
            .await
        {
            ControlFlow::Break(error) => return ControlFlow::Break(error),
            ControlFlow::Continue(error) => failure = error.or(failure),
        }
    }
    ControlFlow::Continue(failure)
}

async fn run_one_no_scan(
    ctx: &Turn<'_>,
    ticket: &DueTicket,
    blocked: &HashSet<String>,
) -> Option<Error> {
    if !ticket.done_evidence && blocked.contains(&ticket.id) {
        return closed_turn_prepared(
            ctx.primary,
            ctx.project,
            &ticket.id,
            ClosedScan::blocked_purge(),
        )
        .await
        .err();
    }
    closed_turn(ctx.primary, ctx.project, &ticket.id)
        .await
        .err()
}

pub(super) async fn run_with_scan(
    ctx: &Turn<'_>,
    next: &mut Sweep,
    turn_due: &[DueTicket],
    batch: &PrecheckedBatch,
    mut active: ActiveProjectScan,
) -> Result<Option<Error>, Error> {
    let ready_by_id: HashMap<&str, &ReadyPurgeTicket> = batch
        .ready
        .iter()
        .map(|t| (t.task_id.as_str(), t))
        .collect();
    let mut keep_active = true;
    let mut failure = None;
    for ticket in turn_due {
        let choice = classify_ticket(ctx.project, ticket, &batch.blocked, &ready_by_id, &active);
        let Some(outcome) = execute_choice(ctx, &ticket.id, choice, &active).await else {
            next.tickets_complete = false;
            keep_active = false;
            break;
        };
        match ctx
            .sweep
            .settle_ticket(ctx.project, next, ticket.id.clone(), outcome)
            .await
        {
            ControlFlow::Break(error) => {
                failure = Some(error);
                break;
            }
            ControlFlow::Continue(error) => failure = error.or(failure),
        }
    }
    if keep_active {
        active.needs_catch_up = true;
        ctx.sweep.store_scan(active).await;
    }
    Ok(failure)
}

async fn execute_choice(
    ctx: &Turn<'_>,
    ticket_id: &str,
    choice: TicketChoice<'_>,
    active: &ActiveProjectScan,
) -> Option<Option<Error>> {
    match choice {
        TicketChoice::DoneEvidence => {
            Some(closed_turn(ctx.primary, ctx.project, ticket_id).await.err())
        }
        TicketChoice::Blocked => Some(
            closed_turn_prepared(
                ctx.primary,
                ctx.project,
                ticket_id,
                ClosedScan::blocked_purge(),
            )
            .await
            .err(),
        ),
        TicketChoice::Ready(ready) => Some(run_ready_ticket(ctx, ready, active).await),
        TicketChoice::Uncovered => None,
    }
}

async fn run_ready_ticket(
    ctx: &Turn<'_>,
    ready: &ReadyPurgeTicket,
    active: &ActiveProjectScan,
) -> Option<Error> {
    let projected = active.receipts.project_ticket(&ready.task_id);
    let overflowed = projected.as_ref().is_some_and(|scan| scan.overflowed);
    let mut prepared = ClosedScan::prepared_purge(active.previews.clone(), projected);
    if overflowed
        && let Err(error) =
            narrow_shared_overflow(ctx.primary, ctx.project, &ready.task_id, &mut prepared).await
    {
        return Some(error);
    }
    closed_turn_prepared(ctx.primary, ctx.project, &ready.task_id, prepared)
        .await
        .err()
}
