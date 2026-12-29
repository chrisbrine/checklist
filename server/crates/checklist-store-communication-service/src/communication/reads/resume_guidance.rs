//! Stale-generation resume guidance and live ack-capability resolution for
//! `session_inbox` and `pending_notes` (CL-1024).

pub(super) use super::generation_guard::ResumeGuidance;
use super::{generation_guard::recovery_triage_entry, inbox_page::Scope, *};
use checklist_domain::identity::Permission;
use checklist_store_core::agent_actions::{AgentAction, LiveAgentActions, workflow_action};
use std::collections::BTreeSet;

#[derive(Default)]
pub(super) struct ProjectAccess {
    pub(super) ack_projects: BTreeSet<String>,
    pub(super) triage_resume_projects: BTreeSet<String>,
    pub(super) work_resume_projects: BTreeSet<String>,
}

pub(super) struct GuidanceFilter<'a> {
    pub(super) task_id: Option<&'a str>,
    pub(super) triage_id: Option<&'a str>,
    pub(super) attempt_id: Option<&'a str>,
    pub(super) include_native_recovery: bool,
}

#[derive(sqlx::FromRow)]
struct AccessRow {
    project_id: String,
    grant_generation: i64,
    permission: String,
    roles: Value,
    attested: Value,
    owner_capabilities: Option<Value>,
    agent: Value,
    workspace: Value,
    machine: Value,
    archived: bool,
    session_project_current: bool,
}

#[derive(sqlx::FromRow)]
struct RecoveryTriageRow {
    project_id: String,
    can_resume_gen: bool,
    work_resume_action: Value,
    triage_resume_action: Value,
    recovery_triage: Value,
}

pub(super) async fn load_access(
    db: &mut PgConnection,
    scope: &Scope<'_>,
) -> Result<ProjectAccess, ReadError> {
    let mut access = ProjectAccess::default();
    if scope.projects.is_empty() {
        return Ok(access);
    }
    let rows: Vec<AccessRow> = sqlx::query_as(include_str!("caller_project_access.sql"))
        .bind(scope.caller.id.as_str())
        .bind(scope.caller.generation)
        .bind(scope.projects)
        .fetch_all(&mut *db)
        .await?;
    rows.into_iter()
        .for_each(|row| record_access(&mut access, row));
    if scope.designation.is_some() {
        access.ack_projects.extend(
            scope
                .projects
                .iter()
                .filter(|p| !scope.eligible.iter().any(|e| e == *p))
                .cloned(),
        );
    }
    Ok(access)
}

fn record_access(access: &mut ProjectAccess, row: AccessRow) {
    let project = row.project_id.clone();
    let live = LiveAgentActions::from_row(
        row.project_id,
        row.grant_generation,
        row.permission,
        row.roles,
        [row.attested, row.agent, row.workspace, row.machine],
        row.owner_capabilities,
    );
    let active = !row.archived && row.session_project_current;
    if active
        && PICKUP_ROLES.into_iter().any(|role| {
            live.permits(AgentAction {
                method: "message_ack",
                capability: "message_ack",
                role,
                permission: Permission::Write,
            })
        })
    {
        access.ack_projects.insert(project.clone());
    }
    if active
        && live.permits(AgentAction {
            method: "triage_orchestrate",
            capability: "triage_orchestrate",
            role: "orchestrator",
            permission: Permission::Write,
        })
    {
        access.triage_resume_projects.insert(project.clone());
    }
    if workflow_action(&live, "work_resume").is_some() {
        access.work_resume_projects.insert(project);
    }
}

pub(super) async fn load_guidance(
    db: &mut PgConnection,
    scope: &Scope<'_>,
    access: &ProjectAccess,
    filter: GuidanceFilter<'_>,
) -> Result<ResumeGuidance, ReadError> {
    if scope.caller.generation <= 1 || scope.projects.is_empty() {
        return Ok(ResumeGuidance::default());
    }
    let triages: Vec<RecoveryTriageRow> = sqlx::query_as(include_str!("recovery_triages.sql"))
        .bind(scope.projects)
        .bind(scope.caller.id.as_str())
        .bind(scope.caller.generation)
        .bind(filter.task_id)
        .bind(filter.triage_id)
        .fetch_all(&mut *db)
        .await?;
    let attempts: Vec<(String, Value)> = sqlx::query_as(include_str!("stale_attempts.sql"))
        .bind(scope.projects)
        .bind(scope.caller.id.as_str())
        .bind(scope.caller.generation)
        .bind(filter.task_id)
        .bind(filter.attempt_id)
        .fetch_all(&mut *db)
        .await?;
    let resumable_stale_count: i64 =
        sqlx::query_scalar(include_str!("resumable_stale_deliveries.sql"))
            .bind(scope.projects)
            .bind(scope.caller.id.as_str())
            .bind(scope.caller.generation)
            .bind(filter.attempt_id)
            .bind(filter.task_id)
            .bind(filter.triage_id)
            .fetch_one(&mut *db)
            .await?;
    let mut guidance = ResumeGuidance {
        resumable_stale_count,
        ..ResumeGuidance::default()
    };
    for row in triages {
        collect_triage(
            db,
            (scope, access),
            row,
            filter.include_native_recovery,
            &mut guidance,
        )
        .await?;
    }
    for (project, action) in attempts {
        if access.work_resume_projects.contains(&project) {
            guidance.next_actions.push(action);
        }
    }
    Ok(guidance)
}

async fn collect_triage(
    db: &mut PgConnection,
    (scope, access): (&Scope<'_>, &ProjectAccess),
    row: RecoveryTriageRow,
    include_recovery: bool,
    guidance: &mut ResumeGuidance,
) -> Result<(), ReadError> {
    if access.work_resume_projects.contains(&row.project_id) {
        guidance.next_actions.push(row.work_resume_action);
    }
    let resumable = row.can_resume_gen && access.triage_resume_projects.contains(&row.project_id);
    if resumable {
        guidance.next_actions.push(row.triage_resume_action.clone());
    }
    if include_recovery {
        let triage = recovery_triage_entry(
            row.recovery_triage,
            &row.triage_resume_action["arguments"],
            resumable,
        );
        let rows = native_recovery(
            db,
            &row.project_id,
            (scope.caller.id.as_str(), scope.caller.generation),
            &triage,
        )
        .await?;
        guidance.recovery_entries.extend(rows);
    }
    Ok(())
}
