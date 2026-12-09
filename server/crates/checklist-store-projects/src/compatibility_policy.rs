//! Compatibility policy validation and previews over admitted project state.
use crate::{self as projects, Fault};
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;

fn normalize_policy(raw: &Value, current: &Value) -> Result<Value, Fault> {
    validate_raw_policy(raw, current)?;
    let mut policy = projects::effective_policy(raw, "");
    policy["agent_rule_changes"] = current["policy"]["agent_rule_changes"].clone();
    if let Some(coordinator) = raw.get("coordinator_session_id") {
        projects::id(coordinator)?;
    }
    let providers = policy["allowed_providers"]
        .as_array()
        .ok_or(Error::InvalidInput)?;
    if providers.is_empty() || !valid_choices(providers, &["codex", "claude", "gemini"]) {
        return Err(Fault::code("INVALID_INPUT"));
    }
    validate_policy_rules(&policy, providers)?;
    if let Some(requirements) = policy.get("review_requirements") {
        validate_review_requirements(requirements)?;
    }
    validate_kind_overrides(&policy, providers)?;
    if serde_json::to_vec(&policy)
        .map_err(|_| Error::InvalidInput)?
        .len()
        > 64 * 1024
    {
        return Err(Fault::code("RESULT_TOO_LARGE"));
    }
    Ok(policy)
}

fn valid_choices(values: &[Value], allowed: &[&str]) -> bool {
    let mut seen = std::collections::BTreeSet::new();
    values.iter().all(|value| {
        value
            .as_str()
            .is_some_and(|v| allowed.contains(&v) && seen.insert(v))
    })
}

fn validate_review_requirements(config: &Value) -> Result<(), Fault> {
    const KINDS: &[&str] = &["work", "bug", "asset", "playtest", "question"];
    if config.as_object().is_none_or(|fields| {
        !fields
            .keys()
            .all(|key| matches!(key.as_str(), "default" | "kind_overrides"))
    }) {
        return Err(Fault::code("INVALID_INPUT"));
    }
    let overrides = config
        .get("kind_overrides")
        .map(|value| {
            value
                .as_array()
                .filter(|rows| rows.len() <= KINDS.len())
                .ok_or(Error::InvalidInput)
        })
        .transpose()?;
    let mut kinds = std::collections::BTreeSet::new();
    for row in overrides.into_iter().flatten() {
        if row.as_object().is_none_or(|row| row.len() != 2)
            || !row["kind"]
                .as_str()
                .is_some_and(|kind| KINDS.contains(&kind) && kinds.insert(kind))
        {
            return Err(Fault::code("INVALID_INPUT"));
        }
    }
    for rule in config.get("default").into_iter().chain(
        overrides
            .into_iter()
            .flatten()
            .map(|row| &row["requirement"]),
    ) {
        validate_review_rule(rule)?;
    }
    Ok(())
}

fn validate_policy_rules(policy: &Value, providers: &[Value]) -> Result<(), Fault> {
    if let Some(gates) = policy.get("required_gates")
        && !gates
            .as_array()
            .is_some_and(|gates| valid_choices(gates, &["review", "human_approval"]))
    {
        return Err(Fault::code("INVALID_INPUT"));
    }
    if let Some(roles) = policy.get("roles") {
        for (role, rule) in roles.as_object().ok_or(Error::InvalidInput)? {
            validate_role_rule(role, rule, providers)?;
        }
    }
    Ok(())
}

pub async fn preview_policy(
    db: &mut PgConnection,
    project: &str,
    current: &Value,
    args: &Value,
) -> Result<Value, Fault> {
    use checklist_domain::identity::Digest;
    let mode = match args.get("mode") {
        None => "future_attempts",
        Some(value) => value
            .as_str()
            .filter(|mode| matches!(*mode, "future_attempts" | "checkpoint_active"))
            .ok_or(Error::InvalidInput)?,
    };
    let policy = normalize_policy(&args["policy"], current)?;
    let (tasks, mut active) = policy_rows(db, project).await?;
    let PolicyImpact {
        affected,
        queued,
        denied,
        submitted,
    } = policy_impact(tasks, current, &policy, mode)?;
    project_active_rounds(&mut active, &policy, mode)?;
    let mut preview = json!({
        "project_id":project,"project_revision":current["revision"],"policy_revision":current["policy_revision"],
        "mode":mode,"policy":policy,"affected_tasks":affected,"queued_task_ids":queued,
        "denied_future_claims":denied,"active_rounds":active,"submitted_rounds":submitted,
        "warning":"Service revocation does not stop external processes or release filesystem reservations."
    });
    if serde_json::to_vec(&preview)
        .map_err(|_| Error::Conflict)?
        .len()
        > 110 * 1024
    {
        return Err(Fault::code("RESULT_TOO_LARGE"));
    }
    preview["digest"] = json!(Digest::canonical(&preview).map_err(|_| Error::Conflict)?);
    Ok(preview)
}

fn validate_raw_policy(raw: &Value, current: &Value) -> Result<(), Fault> {
    let allowed_fields = [
        "routing_preset",
        "allowed_providers",
        "roles",
        "required_gates",
        "task_kind_overrides",
        "review_batch_policy",
        "lane_capacities",
        "assistant_relay_grants",
        "coordinator_session_id",
        "allow_human_decision_evidence",
        "review_requirements",
        "agent_rule_changes",
        "release_set_holds",
    ];
    let fields = raw.as_object().ok_or(Error::InvalidInput)?;
    if !fields
        .keys()
        .all(|field| allowed_fields.contains(&field.as_str()))
    {
        return Err(Fault::code("INVALID_INPUT"));
    }
    require_current_rule_switch(raw, current)?;
    if let Some(assistant) = raw.get("assistant_relay_grants")
        && assistant
            .as_object()
            .is_none_or(|grants| grants.values().any(|value| value != false))
    {
        return Err(Fault::code("FORBIDDEN"));
    }
    validate_policy_values(raw)?;
    validate_lane_capacities(raw)?;
    Ok(())
}

pub fn require_current_rule_switch(raw: &Value, current: &Value) -> Result<(), Fault> {
    if let Some(proposed_switch) = raw.get("agent_rule_changes")
        && proposed_switch != &current["policy"]["agent_rule_changes"]
    {
        return Err(Fault::code("HUMAN_CHANNEL_REQUIRED"));
    }
    Ok(())
}

pub async fn retire_icon_reference(db: &mut PgConnection, project: &str) -> Result<(), Error> {
    sqlx::query(
        "UPDATE checklist.object_references SET active=false
         WHERE project_id=$1 AND ref_id=$1 AND ref_kind IN ('project','project_icon')
           AND representation='icon' AND active",
    )
    .bind(project)
    .execute(db)
    .await?;
    Ok(())
}

fn validate_policy_values(raw: &Value) -> Result<(), Fault> {
    for (field, values) in [
        (
            "routing_preset",
            &["shared", "claude_coordinates", "codex_led"][..],
        ),
        (
            "review_batch_policy",
            &["complete_passing_independently", "hold_passing_for_batch"],
        ),
    ] {
        if raw.get(field).is_some() && !raw[field].as_str().is_some_and(|v| values.contains(&v)) {
            return Err(Fault::code("INVALID_INPUT"));
        }
    }
    for field in ["allow_human_decision_evidence", "release_set_holds"] {
        if raw.get(field).is_some() && !raw[field].is_boolean() {
            return Err(Fault::code("INVALID_INPUT"));
        }
    }
    if raw.get("allowed_providers").is_some_and(|v| !v.is_array())
        || raw.get("roles").is_some_and(|v| !v.is_object())
        || raw
            .get("review_requirements")
            .is_some_and(|v| !v.is_object())
        || raw
            .get("task_kind_overrides")
            .is_some_and(|v| !v.is_array())
    {
        return Err(Fault::code("INVALID_INPUT"));
    }
    Ok(())
}

fn validate_lane_capacities(raw: &Value) -> Result<(), Fault> {
    if let Some(lanes) = raw.get("lane_capacities")
        && lanes.as_object().is_none_or(|lanes| {
            lanes.len() > 16
                || lanes.iter().any(|(name, units)| {
                    name.len() > 80
                        || !name.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
                        || !name.bytes().all(|b| {
                            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-')
                        })
                        || !units
                            .as_i64()
                            .is_some_and(|units| (1..=32).contains(&units))
                })
        })
    {
        return Err(Fault::code("INVALID_INPUT"));
    }
    Ok(())
}

fn validate_kind_overrides(policy: &Value, providers: &[Value]) -> Result<(), Fault> {
    let kinds = policy["task_kind_overrides"]
        .as_array()
        .ok_or(Error::InvalidInput)?;
    let mut seen = std::collections::BTreeSet::new();
    for rules in kinds {
        let kind = rules["kind"].as_str().ok_or(Error::InvalidInput)?;
        if !["work", "bug", "asset", "playtest", "question"].contains(&kind)
            || !seen.insert(kind)
            || rules.as_object().is_none_or(|fields| {
                fields.len() < 2
                    || !fields.keys().all(|field| {
                        matches!(
                            field.as_str(),
                            "kind" | "required_gates" | "roles" | "allow_human_decision_evidence"
                        )
                    })
            })
            || rules
                .get("allow_human_decision_evidence")
                .is_some_and(|v| !v.is_boolean())
        {
            return Err(Fault::code("INVALID_INPUT"));
        }
        validate_policy_rules(rules, providers)?;
    }
    Ok(())
}

fn validate_review_rule(rule: &Value) -> Result<(), Fault> {
    const EVIDENCE: &[&str] = &["reviewer_report", "source_capture", "image", "text_record"];
    if rule.as_object().is_none_or(|fields| fields.len() != 3) {
        return Err(Fault::code("INVALID_INPUT"));
    }
    projects::string(&rule["reject_bar"], 4000, false)?;
    if !rule["required_evidence_types"]
        .as_array()
        .is_some_and(|classes| valid_choices(classes, EVIDENCE))
    {
        return Err(Fault::code("INVALID_INPUT"));
    }
    let checks = rule["checks"]
        .as_array()
        .filter(|checks| checks.len() <= 20)
        .ok_or(Error::InvalidInput)?;
    let mut ids = std::collections::BTreeSet::new();
    for check in checks {
        if check.as_object().is_none_or(|fields| fields.len() != 2)
            || !ids.insert(projects::string(&check["id"], 256, false)?)
        {
            return Err(Fault::code("INVALID_INPUT"));
        }
        projects::string(&check["text"], 2000, false)?;
    }
    Ok(())
}

fn validate_role_rule(role: &str, rule: &Value, providers: &[Value]) -> Result<(), Fault> {
    if !["coordinator", "implementer", "reviewer"].contains(&role)
        || rule.as_object().is_none_or(|rule| {
            !rule.keys().all(|key| {
                matches!(
                    key.as_str(),
                    "providers" | "preferred_provider" | "preferred_models"
                )
            })
        })
    {
        return Err(Fault::code("INVALID_INPUT"));
    }
    let selected = rule["providers"].as_array().ok_or(Error::InvalidInput)?;
    let mut seen = std::collections::BTreeSet::new();
    if selected.is_empty()
        || !selected.iter().all(|p| {
            p.as_str()
                .is_some_and(|name| providers.contains(p) && seen.insert(name))
        })
    {
        return Err(Fault::code("POLICY_DENIED"));
    }
    if !rule["preferred_provider"].is_null() && !selected.contains(&rule["preferred_provider"]) {
        return Err(Fault::code("INVALID_INPUT"));
    }
    validate_models(rule)?;
    Ok(())
}

fn validate_models(rule: &Value) -> Result<(), Fault> {
    if let Some(models) = rule.get("preferred_models") {
        let mut seen = std::collections::BTreeSet::new();
        if models.as_array().is_none_or(|models| {
            models.len() > 8
                || !models.iter().all(|m| {
                    m.as_str()
                        .is_some_and(|m| !m.is_empty() && m.len() <= 160 && seen.insert(m))
                })
        }) {
            return Err(Fault::code("INVALID_INPUT"));
        }
    }
    Ok(())
}

async fn policy_rows(
    db: &mut PgConnection,
    project: &str,
) -> Result<(Vec<Value>, Vec<Value>), Fault> {
    let tasks: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('task_id',t.id,'revision',t.revision,'key',t.key,'title',t.title,
                  'kind',coalesce(t.kind,'work'),'status_category',s.category,'active',t.active_attempt_id IS NOT NULL,
                  'current_manifest_id',t.current_manifest_id)
         FROM checklist.tickets t JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
         WHERE t.project_id=$1 AND NOT(t.purged OR t.trashed OR t.archived)
           AND s.category NOT IN ('done','canceled','cancelled')
         ORDER BY t.storage_order LIMIT 1001",
    ).bind(project).fetch_all(&mut *db).await?;
    let active: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('attempt_id',a.id,'revision',a.revision,'task_id',a.task_id,'key',t.key,
                  'title',t.title,'task_kind',coalesce(t.kind,'work'),'session_id',a.session_id,
                  'provider',s.provider,'role',CASE WHEN a.phase='review' THEN 'reviewer' ELSE 'implementer' END)
         FROM checklist.attempts a JOIN checklist.tickets t ON t.project_id=a.project_id AND t.id=a.task_id
           LEFT JOIN checklist.sessions s ON s.id=a.session_id
         WHERE a.project_id=$1 AND a.state='active' ORDER BY a.started_at,a.id LIMIT 1001",
    ).bind(project).fetch_all(&mut *db).await?;
    if tasks.len() > 1000 || active.len() > 1000 {
        return Err(Fault::code("RESULT_TOO_LARGE"));
    }
    Ok((tasks, active))
}

struct PolicyImpact {
    affected: Vec<Value>,
    queued: Vec<Value>,
    denied: Vec<Value>,
    submitted: Vec<Value>,
}

fn policy_impact(
    tasks: Vec<Value>,
    current: &Value,
    policy: &Value,
    mode: &str,
) -> Result<PolicyImpact, Fault> {
    let mut affected = Vec::new();
    let mut queued = Vec::new();
    let mut denied = Vec::new();
    let mut submitted = Vec::new();
    for mut task in tasks {
        let kind = task["kind"].as_str().unwrap_or("work");
        let before = projects::effective_policy(&current["policy"], kind);
        let after = projects::effective_policy(policy, kind);
        if before == after && mode == "future_attempts" {
            continue;
        }
        task["before_gates"] = before["required_gates"].clone();
        task["after_gates"] = after["required_gates"].clone();
        task["eligible_implementers"] = after["roles"]["implementer"]["providers"].clone();
        task["completion_contract"] = json!(if mode == "checkpoint_active" {
            "explicit_reconciliation_required"
        } else {
            "existing_round_preserved"
        });
        if task["status_category"] == "queued" {
            queued.push(task["task_id"].clone());
        }
        if task["current_manifest_id"].is_string() {
            submitted.push(json!({"task_id":task["task_id"],"key":task["key"],"title":task["title"],
                "manifest_id":task["current_manifest_id"],"reconciliation_required":mode=="checkpoint_active"}));
        }
        denied.extend(denied_providers(&task, &before, &after)?);
        affected.push(task);
    }
    Ok(PolicyImpact {
        affected,
        queued,
        denied,
        submitted,
    })
}

fn project_active_rounds(active: &mut [Value], policy: &Value, mode: &str) -> Result<(), Fault> {
    for round in active {
        let effective =
            projects::effective_policy(policy, round["task_kind"].as_str().unwrap_or("work"));
        let role = round["role"].as_str().ok_or(Error::Conflict)?;
        let revoked = round["provider"].is_string()
            && !effective["roles"][role]["providers"]
                .as_array()
                .is_some_and(|providers| providers.contains(&round["provider"]));
        round["authority_revoked"] = json!(revoked);
        round["acknowledgment_required"] = json!(mode == "checkpoint_active");
        round["external_process_stopped"] = json!(false);
    }
    Ok(())
}

fn denied_providers(task: &Value, before: &Value, after: &Value) -> Result<Vec<Value>, Fault> {
    let mut denied = Vec::new();
    for role in ["coordinator", "implementer", "reviewer"] {
        let after = after["roles"][role]["providers"]
            .as_array()
            .ok_or(Error::Conflict)?;
        let removed: Vec<_> = before["roles"][role]["providers"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|provider| !after.contains(provider))
            .collect();
        if !removed.is_empty() {
            denied.push(
                json!({"task_id":task["task_id"],"key":task["key"],"title":task["title"],
                    "role":role,"denied_providers":removed,"eligible_providers":after}),
            );
        }
    }
    Ok(denied)
}
