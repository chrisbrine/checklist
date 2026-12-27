//! Read 5: `TicketHealth` (`/v1/projects/{p}/tickets/{t}/health`).
//! Reuses `checklist-store-activity::health_state` so quiet-threshold math matches native work health.

use crate::{
    RecordReply, RecordScope,
    fence::PreparedRead,
    format::{
        MAX_CONVERSATIONS, clean_id, clean_timestamp, opt_id, opt_non_empty, unix_to_rfc3339,
    },
    health_warnings::collect_warnings,
};
use checklist_domain::protocol::dto::{Conversation, Reason, TicketHealth};
use checklist_store_activity::{
    health::{HealthFacts, HealthTarget, Progress},
    health_state::{State, Ticket, next_check},
};
use checklist_store_core::Error;
use serde_json::json;
use sqlx::PgConnection;

#[derive(sqlx::FromRow)]
struct HealthCoreRow {
    #[sqlx(flatten)]
    ticket: Ticket,
    status_category: String,
    archived_scope: bool,
    now_epoch: i64,
    target_kind: Option<String>,
    target_id: Option<String>,
    target_phase: Option<String>,
    target_session_id: Option<String>,
    target_generation: Option<i64>,
    target_session_state: Option<String>,
    target_last_seen: Option<String>,
    target_progress_at: Option<i64>,
    target_progress_id: Option<String>,
    target_label: Option<String>,
    attempt_waiting: Option<String>,
    attempt_checkpoint_at: Option<String>,
    coord_wait_reason: Option<String>,
    coord_wait_actor: Option<String>,
    coord_wait_at: Option<String>,
    coord_wait_due_at: Option<String>,
    running_sources: i64,
}

#[derive(sqlx::FromRow)]
struct ConversationRow {
    label: Option<String>,
    provider: String,
    role: Option<String>,
    lifecycle: String,
    observation: String,
}

pub(crate) async fn read(
    db: &mut PgConnection,
    scope: &RecordScope<'_>,
    prep: &PreparedRead<'_>,
) -> Result<RecordReply, Error> {
    let core: HealthCoreRow = sqlx::query_as(include_str!("sql/health_core.sql"))
        .bind(scope.project)
        .bind(scope.object)
        .bind(scope.can_read_agents)
        .fetch_optional(&mut *db)
        .await?
        .ok_or(Error::NotFound)?;
    let conv_rows: Vec<ConversationRow> =
        sqlx::query_as(include_str!("sql/health_conversations.sql"))
            .bind(scope.project)
            .bind(scope.object)
            .bind(scope.can_read_agents)
            .fetch_all(&mut *db)
            .await?;
    let conversations = conv_rows
        .into_iter()
        .take(MAX_CONVERSATIONS)
        .map(|row| project_conversation(row, scope.can_read_agents))
        .collect();
    let item = build_health(scope, &core, conversations)?;
    RecordReply::json(
        scope,
        json!({"schema_version": 1, "item": item}),
        Some(prep.plain.clone()),
    )
}

fn build_health(
    scope: &RecordScope<'_>,
    core: &HealthCoreRow,
    conversations: Vec<Conversation>,
) -> Result<TicketHealth, Error> {
    let facts = build_facts(core);
    let saved = core.ticket.state()?;
    let settings = core.ticket.settings()?;
    let current = is_current_state(&saved, &core.ticket, &facts);
    let active = !core.archived_scope && core.ticket.eligible(&facts);
    let pending = saved.open.as_ref().filter(|_| current && active);
    let quiet_after = active
        .then(|| {
            next_check(
                &saved,
                &core.ticket,
                &facts,
                settings,
                current,
                core.now_epoch,
            )
        })
        .flatten()
        .and_then(unix_to_rfc3339);
    let last_sign_at = facts
        .progress
        .as_ref()
        .and_then(|p| unix_to_rfc3339(p.at))
        .or_else(|| clean_timestamp(facts.last_seen.as_deref()));
    let flags = (active, current);
    let (wait, wait_due_at) = derive_wait(
        core,
        &saved,
        flags,
        settings.inactivity_minutes,
        scope.can_read_agents,
    );
    let warnings = collect_warnings(
        core.archived_scope,
        core.running_sources,
        &saved,
        &facts,
        flags,
        settings.enabled,
    );
    Ok(TicketHealth {
        task_id: scope.object.to_owned(),
        project_id: scope.project.to_owned(),
        warnings,
        wait,
        wait_due_at,
        check_open: pending.is_some(),
        last_sign_at,
        quiet_after,
        conversations,
    })
}

fn build_facts(core: &HealthCoreRow) -> HealthFacts {
    let target = match (
        &core.target_kind,
        &core.target_id,
        &core.target_phase,
        &core.target_session_id,
        core.target_generation,
    ) {
        (Some(kind), Some(id), Some(phase), Some(session_id), Some(generation)) => {
            Some(HealthTarget {
                kind: kind.clone(),
                id: id.clone(),
                phase: phase.clone(),
                session_id: session_id.clone(),
                generation,
            })
        }
        _ => None,
    };
    let progress = target.as_ref().and_then(|t| {
        Some(Progress {
            at: core.target_progress_at?,
            token: core.target_progress_id.clone()?,
            clock: if t.kind == "attempt" {
                "attempt"
            } else {
                "orchestration"
            }
            .to_owned(),
        })
    });
    let active_attention = !core.archived_scope
        && (matches!(core.status_category.as_str(), "active" | "review") || target.is_some());
    HealthFacts {
        active_attention,
        target,
        progress,
        session_state: core.target_session_state.clone(),
        last_seen: core.target_last_seen.clone(),
        known_waits: Vec::new(),
        running_jobs: Vec::new(),
    }
}

fn is_current_state(saved: &State, ticket: &Ticket, facts: &HealthFacts) -> bool {
    saved.target == facts.target
        && saved.acceptance.is_none_or(|old| old == ticket.acceptance)
        && saved.manifest == ticket.manifest
}

fn derive_wait(
    core: &HealthCoreRow,
    saved: &State,
    (active, current): (bool, bool),
    inactivity_minutes: u16,
    can_read_agents: bool,
) -> (Option<Reason>, Option<String>) {
    let target_actor = can_read_agents
        .then(|| opt_non_empty(core.target_label.as_deref()))
        .flatten();
    if let Some(wait) = saved.wait.as_ref().filter(|_| current && active) {
        let due = unix_to_rfc3339(
            wait.since
                .max(saved.baseline)
                .saturating_add(i64::from(inactivity_minutes) * 60),
        );
        return (
            Some(Reason {
                text: wait.reason.clone(),
                actor: target_actor,
                at: unix_to_rfc3339(wait.since),
            }),
            due,
        );
    }
    if let Some(text) = opt_non_empty(core.attempt_waiting.as_deref()) {
        return (
            Some(Reason {
                text,
                actor: target_actor,
                at: clean_timestamp(core.attempt_checkpoint_at.as_deref()),
            }),
            None,
        );
    }
    let Some(text) = opt_non_empty(core.coord_wait_reason.as_deref()) else {
        return (None, None);
    };
    let actor = can_read_agents
        .then(|| opt_non_empty(core.coord_wait_actor.as_deref()))
        .flatten();
    (
        Some(Reason {
            text,
            actor,
            at: clean_timestamp(core.coord_wait_at.as_deref()),
        }),
        clean_timestamp(core.coord_wait_due_at.as_deref()),
    )
}

fn project_conversation(row: ConversationRow, can_read_agents: bool) -> Conversation {
    Conversation {
        label: can_read_agents
            .then(|| opt_non_empty(row.label.as_deref()))
            .flatten(),
        provider: clean_id(Some(&row.provider), "unknown"),
        role: opt_id(row.role.as_deref()),
        lifecycle: clean_id(Some(&row.lifecycle), "unknown"),
        observation: if row.observation == "observed" {
            "observed"
        } else {
            "unknown"
        }
        .to_owned(),
    }
}
