//! Authoritative workflow eligibility loader for worker `task_context`.

#[path = "rules.rs"]
mod rules;

use self::rules::{
    ActiveAttemptFacts, CallerGrants, CompletionFacts, ContextEligibility, ReleaseSetFacts,
    ReviewRequestFacts, TicketEligibilityInput, evaluate, manifest_valid,
    provider_allowed_for_role,
};
use super::{Error, PgConnection, ReadError, Value, json};
use checklist_store_projects::effective_policy;
use serde_json::Map;

const MANIFEST_REFS: &str = include_str!("manifest_refs.sql");

pub(super) struct ContextSnapshot<'a> {
    pub project: &'a str,
    pub task: &'a str,
    pub session: &'a str,
    pub settings: &'a Value,
    pub ticket: &'a Value,
    pub open_requests: &'a [Value],
    pub direction_cursor: Option<&'a str>,
    pub has_applicable_pins: bool,
}

pub(super) async fn evaluate_worker(
    db: &mut PgConnection,
    snapshot: &ContextSnapshot<'_>,
) -> Result<ContextEligibility, ReadError> {
    let acceptance_rev = snapshot.ticket["acceptance_revision"].as_i64().unwrap_or(1);
    let sql = include_str!("eligibility.sql").replace("{manifest_refs_valid}", MANIFEST_REFS);
    let raw: Value = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .bind(snapshot.project)
        .bind(snapshot.task)
        .bind(snapshot.session)
        .bind(snapshot.ticket["active_attempt_id"].as_str())
        .bind(snapshot.ticket["current_manifest_id"].as_str())
        .bind(acceptance_rev)
        .fetch_one(&mut *db)
        .await?;
    let release_set = load_release_set(db, snapshot).await?;
    let input = build_input(snapshot, &raw, release_set, acceptance_rev)?;
    Ok(evaluate(&input))
}

async fn load_release_set(
    db: &mut PgConnection,
    snapshot: &ContextSnapshot<'_>,
) -> Result<Option<ReleaseSetFacts>, ReadError> {
    let Some(name) = snapshot.ticket["release_hold"]["release_set"].as_str() else {
        return Ok(None);
    };
    let sql = include_str!("release_set.sql").replace("{manifest_refs_valid}", MANIFEST_REFS);
    let rows: Vec<(String, i64, bool, Option<String>, Value)> =
        sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(snapshot.project)
            .bind(name)
            .fetch_all(db)
            .await?;
    let mut expected_task_revisions = Map::new();
    let mut all_members_ready = !rows.is_empty();
    for (id, revision, ready, digest_hex, evidence) in &rows {
        expected_task_revisions.insert(id.clone(), json!(revision));
        all_members_ready &= *ready && manifest_valid(digest_hex.as_deref(), evidence);
    }
    Ok(Some(ReleaseSetFacts {
        name: name.to_owned(),
        all_members_ready,
        expected_task_revisions,
    }))
}

fn build_input(
    snapshot: &ContextSnapshot<'_>,
    raw: &Value,
    release_set: Option<ReleaseSetFacts>,
    acceptance_rev: i64,
) -> Result<TicketEligibilityInput, ReadError> {
    let (ticket, settings) = (snapshot.ticket, snapshot.settings);
    let effective = effective_policy(&settings["policy"], str_or(&ticket["kind"], "work"));
    let completion = build_completion(raw, acceptance_rev, release_set);
    let (active_attempt, open_review_requests) =
        build_live_work(snapshot, raw, &effective, &completion);
    Ok(TicketEligibilityInput {
        project_id: snapshot.project.to_owned(),
        task_id: snapshot.task.to_owned(),
        project_archived: settings["archived"] == true,
        agent_rule_changes_allowed: effective["agent_rule_changes"] == "allowed",
        policy_revision: settings["policy_revision"].as_i64().unwrap_or(1),
        effective_policy: effective,
        task_revision: ticket["revision"].as_i64().ok_or(Error::Conflict)?,
        acceptance_revision: acceptance_rev,
        direction_cursor: snapshot.direction_cursor.map(str::to_owned),
        direction_cursor_required: direction_cursor_required(snapshot, raw),
        status_category: str_or(&ticket["status_category"], "unknown").to_owned(),
        readiness: str_or(&ticket["readiness"], "draft").to_owned(),
        brief_non_empty: non_empty(&ticket["brief"]),
        has_epic: non_empty(&ticket["epic_id"]),
        archived: ticket["archived"] == true,
        trashed: ticket["trashed"] == true,
        purged: ticket["purged"] == true,
        superseded: ticket["disposition"] == "superseded",
        assigned_to_human: assigned_to_human(ticket, raw),
        prerequisites_satisfied: ticket["prerequisites_satisfied"] != false,
        active_verification: !ticket["active_verification_request_id"].is_null(),
        current_manifest_id: ticket["current_manifest_id"].as_str().map(str::to_owned),
        queued_status_exists: raw["queued_status_exists"] == true,
        active_status_exists: raw["active_status_exists"] == true,
        review_status_exists: raw["review_status_exists"] == true,
        retirement_safe: raw["retirement_safe"] == true,
        unresolved_directions: id_revisions(&raw["unresolved_directions"]),
        unresolved_direction_count: raw["unresolved_direction_count"].as_i64().unwrap_or(0),
        blocking_request_count: raw["blocking_request_count"].as_i64().unwrap_or(0),
        blocking_findings: id_revisions(&raw["blocking_findings"]),
        blocking_finding_count: raw["blocking_finding_count"].as_i64().unwrap_or(0),
        active_attempt,
        open_review_requests,
        completion,
        caller: build_caller(&raw["caller"]),
    })
}

fn build_live_work(
    snapshot: &ContextSnapshot<'_>,
    raw: &Value,
    effective: &Value,
    completion: &CompletionFacts,
) -> (Option<ActiveAttemptFacts>, Vec<ReviewRequestFacts>) {
    let contributor = raw["caller_is_manifest_contributor"] == true;
    let active_attempt = build_active_attempt(
        &raw["active_attempt"],
        effective,
        contributor,
        raw["caller_orchestrates_ticket_triage"] == true,
        completion.manifest_evidence_valid,
    );
    let open_review_requests = build_review_requests(
        snapshot.open_requests,
        snapshot.ticket["current_manifest_id"].as_str(),
        completion,
        contributor,
    );
    (active_attempt, open_review_requests)
}

fn str_or<'a>(value: &'a Value, default: &'a str) -> &'a str {
    value.as_str().unwrap_or(default)
}

fn direction_cursor_required(snapshot: &ContextSnapshot<'_>, raw: &Value) -> bool {
    raw["direction_count"].as_i64().unwrap_or(0) > 0
        || snapshot.settings["brief"]
            .as_str()
            .is_some_and(|b| !b.is_empty())
        || snapshot.has_applicable_pins
}

fn assigned_to_human(ticket: &Value, raw: &Value) -> bool {
    raw["assigned_owner"] == true
        || ticket["planned_assignee"] == "human"
        || ticket["planned_assignee"]["kind"] == "human"
}

fn non_empty(value: &Value) -> bool {
    value.as_str().is_some_and(|s| !s.trim().is_empty())
}

fn build_caller(value: &Value) -> CallerGrants {
    CallerGrants {
        has_write_binding: value["has_write_binding"] == true,
        permission: value["permission"].as_str().unwrap_or_default().to_owned(),
        roles: value["roles"].clone(),
        attested: value["attested"].clone(),
        owner_capabilities: (!value["owner_capabilities"].is_null())
            .then(|| value["owner_capabilities"].clone()),
        agent: value["agent"].clone(),
        workspace: value["workspace"].clone(),
        machine: value["machine"].clone(),
        provider: value["provider"].as_str().unwrap_or_default().to_owned(),
    }
}

fn build_completion(
    raw: &Value,
    acceptance_rev: i64,
    release_set: Option<ReleaseSetFacts>,
) -> CompletionFacts {
    let manifest = &raw["manifest"];
    let manifest_matches_current =
        manifest.is_object() && manifest["acceptance_revision"].as_i64() == Some(acceptance_rev);
    let manifest_evidence_valid = manifest.is_object()
        && manifest["refs_valid"] == true
        && manifest_valid(manifest["digest_hex"].as_str(), &manifest["evidence"]);
    CompletionFacts {
        manifest_matches_current,
        manifest_evidence_valid,
        required_gates: string_list(&manifest["required_gates"]),
        accepted_verdict_ids: string_list(&manifest["accepted_verdict_ids"]),
        missing_request_gates: string_list(&manifest["missing_request_gates"]),
        has_ticket_source_execution: raw["ticket_source_execution_active"] == true,
        done_status_exists: raw["done_status_exists"] == true,
        release_set,
    }
}

fn draft_ready(value: &Value, effective_policy: &Value, active_review_target_valid: bool) -> bool {
    let reviewer_allowed = value["draft_reviewer_provider"]
        .as_str()
        .is_some_and(|provider| {
            value["draft_reviewer_roles"]
                .as_array()
                .is_some_and(|roles| roles.iter().any(|r| r == "reviewer"))
                && provider_allowed_for_role(effective_policy, provider, true)
        });
    value["draft_binding_valid"] == true
        && active_review_target_valid
        && reviewer_allowed
        && value["draft_reviewer_is_contributor"] != true
}

fn build_active_attempt(
    value: &Value,
    effective_policy: &Value,
    caller_contributor: bool,
    caller_orchestrates: bool,
    manifest_evidence_valid: bool,
) -> Option<ActiveAttemptFacts> {
    if !value.is_object() {
        return None;
    }
    let active_review_target_valid =
        value["active_review_request_valid"] == true && manifest_evidence_valid;
    let draft_ready_for_orchestrator =
        draft_ready(value, effective_policy, active_review_target_valid);
    let draft_submittable_by_caller = draft_ready_for_orchestrator
        && caller_orchestrates
        && value["draft_author_is_caller"] != true;
    Some(ActiveAttemptFacts {
        id: value["id"].as_str().unwrap_or_default().to_owned(),
        revision: value["revision"].as_i64().unwrap_or(1),
        phase: str_or(&value["phase"], "implementation").to_owned(),
        owner_held: value["owner_held"] == true,
        holder_is_caller: value["holder_is_caller"] == true,
        bound_to_caller: value["bound_to_caller"] == true,
        same_store: value["same_store"] == true,
        has_claim_token: value["has_claim_token"] == true,
        returned_from_review: value["returned_from_review"] == true,
        policy_authority_revoked: value["policy_authority_revoked"] == true,
        has_pending_policy: value["has_pending_policy"] == true,
        pending_policy_revision: value["pending_policy_revision"].as_i64(),
        policy_ack_eligible: value["policy_ack_eligible"] == true,
        policy_checkpoint_recorded: value["policy_checkpoint_recorded"] == true,
        has_writable_children: value["has_writable_children"] == true,
        has_active_source_execution: value["has_active_source_execution"] == true,
        has_active_file_scopes: value["has_active_file_scopes"] == true,
        workspace_matches_caller: value["workspace_matches_caller"] == true,
        review_request_id: value["review_request_id"].as_str().map(str::to_owned),
        manifest_id: value["manifest_id"].as_str().map(str::to_owned),
        gate: value["gate"].as_str().map(str::to_owned),
        active_review_target_valid,
        caller_is_review_contributor: caller_contributor,
        draft_ready_for_orchestrator,
        draft_submittable_by_caller,
    })
}

fn build_review_requests(
    open_requests: &[Value],
    current_manifest: Option<&str>,
    completion: &CompletionFacts,
    caller_contributor: bool,
) -> Vec<ReviewRequestFacts> {
    open_requests
        .iter()
        .filter_map(|row| {
            let manifest_id = row["manifest_id"].as_str()?.to_owned();
            let gate = row["gate"].as_str()?.to_owned();
            let current_manifest_match = current_manifest == Some(manifest_id.as_str())
                && completion.manifest_matches_current;
            Some(ReviewRequestFacts {
                id: row["id"].as_str()?.to_owned(),
                manifest_id,
                gate_in_manifest: completion.required_gates.iter().any(|g| g == &gate),
                gate,
                state: row["state"].as_str()?.to_owned(),
                revision: row["revision"].as_i64().unwrap_or(1),
                current_manifest_match,
                caller_is_contributor: current_manifest_match && caller_contributor,
            })
        })
        .collect()
}

fn id_revisions(value: &Value) -> Vec<(String, i64)> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| Some((row["id"].as_str()?.to_owned(), row["revision"].as_i64()?)))
        .collect()
}

fn string_list(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| row.as_str().map(str::to_owned))
        .collect()
}
