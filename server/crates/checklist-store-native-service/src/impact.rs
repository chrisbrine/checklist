//! Read-only change-impact preview across tickets, reservations, evidence, and checks (`work_impact_preview`, CL-726).

mod analyze;
mod carried;
mod checks;
mod db;
mod evidence;
mod format;
mod input;
mod model;
mod paths;
mod profiles;
mod tickets;

use analyze::{collect_scope_conflicts, evaluate_stale_inputs};
use checks::plan_checks;
use db::load_impact;
use evidence::collect_evidence_risk;
use format::{ImpactSections, build_response};
use input::parse_query;
use paths::build_signals;
use profiles::build_ticket_profiles;
use tickets::{collect_acceptance_at_risk, collect_past_regressions, collect_related_tickets};

use checklist_store_projects::ReadError;
use serde_json::Value;
use sqlx::PgConnection;

/// Preview the impact of proposed file/component changes within one authorized project.
/// Strictly read-only: creates no claims, reservations, invalidations, builds, reviews, or dispatches.
pub async fn preview_impact(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
) -> Result<Value, ReadError> {
    let query = parse_query(args)?;
    let signals = build_signals(&query.paths, &query.keywords);
    let loaded = load_impact(db, project, &query, &signals).await?;
    let stale_input_details = evaluate_stale_inputs(&query, &loaded);
    let (active_scope_conflicts, missing_or_stale_scopes) =
        collect_scope_conflicts(project, &query, &loaded);
    let profiles = build_ticket_profiles(&query, &signals, &loaded);
    let related_tickets = collect_related_tickets(project, &query, &loaded, &profiles);
    let past_regressions = collect_past_regressions(project, &signals, &loaded, &profiles);
    let acceptance_criteria_at_risk =
        collect_acceptance_at_risk(project, &signals, &loaded, &profiles);
    let evidence = collect_evidence_risk(project, &query.paths, &signals, &loaded, &profiles);
    let gaps = (
        missing_or_stale_scopes.as_slice(),
        stale_input_details.as_slice(),
        evidence.manifests_missing_paths.as_slice(),
    );
    let checks = plan_checks(
        project,
        &query.paths,
        &loaded,
        &evidence.carried_checks,
        gaps,
    );
    let sec = ImpactSections {
        stale_input_details,
        active_scope_conflicts,
        missing_or_stale_scopes,
        related_tickets,
        past_regressions,
        acceptance_criteria_at_risk,
        evidence,
        checks,
    };
    Ok(build_response(project, &query, &loaded, sec))
}

#[cfg(test)]
#[path = "impact/tests.rs"]
mod tests;
