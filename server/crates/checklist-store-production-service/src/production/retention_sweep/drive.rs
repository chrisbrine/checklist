use super::Turn;
use super::state::{ActiveProjectScan, TicketChoice, classify_ticket};
use checklist_store_core::Error;
use checklist_store_operations::maintenance::Sweep;
use checklist_store_records_service::retention_records::{
    ClosedScan, PrecheckedBatch, ReadyPurgeTicket, closed_turn, closed_turn_prepared,
    narrow_shared_overflow,
};
use checklist_store_retention::retention_records::DueTicket;
use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;

pub(super) async fn run_no_scan(
    ctx: &Turn<'_>,
    next: &mut Sweep,
    turn_due: &[DueTicket],
    blocked: &HashSet<String>,
) -> Result<Option<Error>, Error> {
    let mut failure = None;
    for ticket in turn_due {
        let outcome = run_one_no_scan(ctx, ticket, blocked).await;
        match ctx
            .sweep
            .settle_ticket(ctx.project, next, ticket.id.clone(), outcome)
            .await
        {
            ControlFlow::Break(error) => return Ok(Some(error)),
            ControlFlow::Continue(error) => failure = error.or(failure),
        }
    }
    Ok(failure)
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
        let Some(outcome) = execute_choice(ctx, &ticket.id, choice, &active).await? else {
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
) -> Result<Option<Option<Error>>, Error> {
    match choice {
        TicketChoice::DoneEvidence => Ok(Some(
            closed_turn(ctx.primary, ctx.project, ticket_id).await.err(),
        )),
        TicketChoice::Blocked => Ok(Some(
            closed_turn_prepared(
                ctx.primary,
                ctx.project,
                ticket_id,
                ClosedScan::blocked_purge(),
            )
            .await
            .err(),
        )),
        TicketChoice::Ready(ready) => Ok(Some(run_ready_ticket(ctx, ready, active).await?)),
        TicketChoice::Uncovered => Ok(None),
    }
}

async fn run_ready_ticket(
    ctx: &Turn<'_>,
    ready: &ReadyPurgeTicket,
    active: &ActiveProjectScan,
) -> Result<Option<Error>, Error> {
    let projected = active.receipts.project_ticket(&ready.task_id);
    let overflowed = projected.as_ref().is_some_and(|scan| scan.overflowed);
    let mut prepared = ClosedScan::prepared_purge(active.previews.clone(), projected);
    if overflowed {
        narrow_shared_overflow(ctx.primary, ctx.project, &ready.task_id, &mut prepared).await?;
    }
    Ok(
        closed_turn_prepared(ctx.primary, ctx.project, &ready.task_id, prepared)
            .await
            .err(),
    )
}
