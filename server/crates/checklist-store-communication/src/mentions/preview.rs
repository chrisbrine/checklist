//! Scoped recipient preview, deduplication reasoning, exclusions, and host delivery capability (CL-648).

use super::{Prepare, RouteScope, route};
use crate::write::Write;
use checklist_domain::communication::{Audience, mentions::Target};
use checklist_store_projects::Fault;
use checklist_store_routing::routing::{
    self, PreviewTrace, project_preview_recipients, role_reason,
};
use serde_json::Value;
use sqlx::PgConnection;

pub(super) struct PreviewSummary {
    pub route: routing::Route,
    pub recipients: Vec<Value>,
    pub exclusions: Vec<Value>,
    pub no_current_recipient: bool,
    pub expected_delivery_status: &'static str,
    pub delivery_capability: &'static str,
}

pub(super) async fn build(
    db: &mut PgConnection,
    work: &Write<'_>,
    input: &Prepare,
    explicit: Option<&str>,
    targets: &[Target],
) -> Result<PreviewSummary, Fault> {
    let resolved = route(
        db,
        work,
        RouteScope {
            task: input.task_id.as_deref(),
            triage: input.triage_id.as_deref(),
            audience: input.audience,
            explicit,
            reply_to: input.reply_to.as_deref(),
        },
        targets,
    )
    .await?;
    let mut trace = PreviewTrace::default();
    collect_traces(db, work, (input, explicit, targets, &resolved), &mut trace).await?;
    let ids: Vec<String> = resolved.targets.keys().cloned().collect();
    let caps = routing::session_capabilities(db, &ids).await?;
    let (recipients, overall) = project_preview_recipients(&resolved, &trace.traces, &caps);
    let no_current_recipient = recipients.is_empty();
    let expected_delivery_status = match (no_current_recipient, resolved.pickup) {
        (false, _) => "queued",
        (true, true) => "saved_for_pickup",
        (true, false) => "history_only",
    };
    Ok(PreviewSummary {
        route: resolved,
        recipients,
        exclusions: trace.exclusions,
        no_current_recipient,
        expected_delivery_status,
        delivery_capability: overall.wire(),
    })
}

async fn collect_traces(
    db: &mut PgConnection,
    work: &Write<'_>,
    (input, explicit, targets, resolved): (&Prepare, Option<&str>, &[Target], &routing::Route),
    trace: &mut PreviewTrace,
) -> Result<(), Fault> {
    if let Some(session) = explicit {
        trace.record_explicit(session, resolved);
        return Ok(());
    }
    let sender = work.actor.session.as_deref();
    if input.task_id.is_some() || input.triage_id.is_some() {
        trace_subject(db, work, input, sender, resolved, trace).await?;
    }
    trace_mentions(db, work, targets, sender, trace).await?;
    if let Some(stale) = resolved.stale.as_ref() {
        trace.record_stale(stale);
    }
    Ok(())
}

async fn trace_subject(
    db: &mut PgConnection,
    work: &Write<'_>,
    input: &Prepare,
    sender: Option<&str>,
    resolved: &routing::Route,
    trace: &mut PreviewTrace,
) -> Result<(), Fault> {
    let all = routing::handlers(
        db,
        work.project,
        input.task_id.as_deref(),
        input
            .triage_id
            .as_deref()
            .filter(|_| input.task_id.is_none()),
        Audience::All,
        None,
    )
    .await?;
    let audience = input.audience.unwrap_or_default();
    for target in all.targets.values() {
        trace.record_subject_target(target, input.reply_to.is_some(), audience, sender, resolved);
    }
    let Some(task) = input.task_id.as_deref() else {
        return Ok(());
    };
    if audience == Audience::Holder {
        return Ok(());
    }
    if let Ok(orch) = routing::handlers(
        db,
        work.project,
        Some(task),
        None,
        Audience::Orchestrator,
        sender,
    )
    .await
    {
        record_orchestrator_traces(trace, &orch, resolved);
    }
    Ok(())
}

fn record_orchestrator_traces(
    trace: &mut PreviewTrace,
    orch: &routing::Route,
    resolved: &routing::Route,
) {
    for target in orch.targets.values() {
        if resolved.targets.contains_key(&target.session) {
            trace
                .traces
                .entry(target.session.clone())
                .or_default()
                .push("triage_orchestrator", role_reason("triage_orchestrator"));
        }
    }
}

async fn trace_mentions(
    db: &mut PgConnection,
    work: &Write<'_>,
    targets: &[Target],
    sender: Option<&str>,
    trace: &mut PreviewTrace,
) -> Result<(), Fault> {
    for target in targets {
        trace_mention_target(db, work, target, sender, trace).await?;
    }
    Ok(())
}

async fn trace_mention_target(
    db: &mut PgConnection,
    work: &Write<'_>,
    target: &Target,
    sender: Option<&str>,
    trace: &mut PreviewTrace,
) -> Result<(), Fault> {
    match target {
        Target::Session { session_id, .. } => {
            trace
                .traces
                .entry(session_id.clone())
                .or_default()
                .push("mention", role_reason("mention"));
        }
        Target::Ticket { task_id } => {
            let tagged = routing::handlers(
                db,
                work.project,
                Some(task_id),
                None,
                Audience::Holder,
                sender,
            )
            .await?;
            for holder in tagged.targets.values() {
                trace
                    .traces
                    .entry(holder.session.clone())
                    .or_default()
                    .push(
                        holder.role,
                        format!("Current {} of @mentioned ticket.", holder.role),
                    );
            }
        }
    }
    Ok(())
}
