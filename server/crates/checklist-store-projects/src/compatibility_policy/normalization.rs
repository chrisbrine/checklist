use super::*;

pub(super) fn normalize_policy(raw: &Value, current: &Value) -> Result<Value, Fault> {
    validate_raw_policy(raw, current)?;
    let mut policy = projects::effective_policy(raw, "");
    policy["agent_rule_changes"] = current["policy"]["agent_rule_changes"].clone();
    retain_coordinator(raw, current, &mut policy)?;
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

fn retain_coordinator(raw: &Value, current: &Value, policy: &mut Value) -> Result<(), Fault> {
    if let Some(coordinator) = raw.get("coordinator_session_id") {
        projects::id(coordinator)?;
        if coordinator != &current["policy"]["coordinator_session_id"] {
            return Err(Fault::Rule(
                "INVALID_INPUT",
                json!({"field":"coordinator_session_id"}),
            ));
        }
    }
    if let Some(retained) = current["policy"].get("coordinator_session_id") {
        policy["coordinator_session_id"] = retained.clone();
    }
    Ok(())
}

pub(super) fn preview_mode<'a>(args: &'a Value, current: &Value) -> Result<&'a str, Fault> {
    if args.get("expected_revision").is_some() {
        projects::revision(args, current["revision"].as_i64().ok_or(Error::Conflict)?)?;
    }
    Ok(match args.get("mode") {
        None => "future_attempts",
        Some(value) => value
            .as_str()
            .filter(|mode| matches!(*mode, "future_attempts" | "checkpoint_active"))
            .ok_or(Error::InvalidInput)?,
    })
}
