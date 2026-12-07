use super::*;
use context::ContextChange;

pub(in crate::projects) async fn save_settings(
    db: &mut PgConnection,
    pid: &str,
    current: &Value,
    args: &Value,
    effects: &mut Effects<'_>,
) -> CommandResult {
    validate_fields(args)?;
    let (name, prefix) = edit::identity(current, args, effects.actor.proof.is_some())?;
    let mut details = edit::patch(args)?;
    let policy = policy_args(args)?;
    let context = ContextChange::prepare(db, pid, current, args, effects.actor).await?;
    if let Some(change) = &context {
        change.apply(db, pid, &mut details).await?;
    }
    apply_policy(db, pid, current, policy.as_ref(), effects).await?;
    let revision = edit::persist(
        db,
        pid,
        edit::ProjectPatch {
            name,
            prefix,
            archived: false,
            details,
            bump_project: policy.is_none(),
            bump_settings: true,
            context_revision: context.as_ref().map(|change| change.revision),
        },
    )
    .await?;
    effects.hooks.apply_settings(db, pid, args).await?;
    if let Some(change) = context {
        effects
            .hooks
            .queue_context_notice(db, pid, effects.actor, &change.notice()?)
            .await?;
    }
    effects.events.push(effects.actor.event(
        pid,
        (pid, "project"),
        "project_settings_saved",
        revision,
        json!({"atomic":true,"origin":effects.actor.origin()}),
    ));
    let mut updated = project(db, pid).await?;
    if effects.actor.proof.is_none()
        && let Some(fields) = updated.as_object_mut()
    {
        fields.remove("icon_path");
    }
    Ok(updated)
}

async fn apply_policy(
    db: &mut PgConnection,
    project: &str,
    current: &Value,
    policy: Option<&Value>,
    effects: &mut Effects<'_>,
) -> Result<(), Fault> {
    if let Some(args) = policy {
        effects
            .hooks
            .apply_policy(
                db,
                PolicyChange {
                    project,
                    current,
                    args,
                    actor: effects.actor,
                },
                effects.events,
            )
            .await?;
    }
    Ok(())
}

pub(in crate::projects) fn validate_settings(current: &Value, args: &Value) -> Result<(), Fault> {
    validate_fields(args)?;
    revision(args, current["revision"].as_i64().ok_or(Error::Conflict)?)?;
    if let Some(policy) = args.get("policy") {
        checklist_store_projects::compatibility_policy::require_current_rule_switch(
            policy, current,
        )?;
    }
    policy_args(args)?;
    Ok(())
}

fn validate_fields(args: &Value) -> Result<(), Fault> {
    const FIELDS: &[&str] = &[
        "expected_revision",
        "name",
        "key_prefix",
        "icon",
        "accent",
        "brief",
        "pinned_decisions",
        "default_view",
        "alert_override",
        "capture_defaults",
        "policy",
        "mode",
        "reason",
        "policy_proposal_id",
        "policy_digest",
        "work_health_settings",
        "ticket_cleanup",
    ];
    if args
        .as_object()
        .is_none_or(|fields| !fields.keys().all(|field| FIELDS.contains(&field.as_str())))
    {
        return Err(Fault::code("INVALID_INPUT"));
    }
    if let Some(reason) = args.get("reason") {
        string(reason, 2000, true)?;
    }
    Ok(())
}

fn policy_args(args: &Value) -> Result<Option<Value>, Fault> {
    let policy = args.get("policy");
    let proposal = args.get("policy_proposal_id");
    let digest = args.get("policy_digest");
    let mode = args.get("mode");
    if let Some(mode) = mode
        && !matches!(mode.as_str(), Some("future_attempts" | "checkpoint_active"))
    {
        return Err(Fault::code("INVALID_INPUT"));
    }
    let mut input = json!({"expected_revision":args["expected_revision"]});
    match (policy, proposal, digest) {
        (Some(policy), None, None) if policy.is_object() => {
            input["policy"] = policy.clone();
            if let Some(mode) = mode {
                input["mode"] = mode.clone();
            }
        }
        (None, Some(proposal), Some(digest)) => {
            input["proposal_id"] = json!(id(proposal)?);
            input["digest"] = json!(string(digest, 128, false)?);
        }
        (None, None, None) => return Ok(None),
        _ => return Err(Fault::code("INVALID_INPUT")),
    }
    if let Some(reason) = args.get("reason") {
        input["reason"] = reason.clone();
    }
    Ok(Some(input))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_policy_uses_the_exact_proposal_and_digest() {
        let input = policy_args(&json!({
            "policy_proposal_id":"proposal-1", "policy_digest":"digest-1",
            "mode":"future_attempts", "expected_revision":7, "reason":"Update reviewed rules"
        }))
        .unwrap();
        assert_eq!(
            input,
            Some(json!({
                "proposal_id":"proposal-1", "digest":"digest-1",
                "expected_revision":7, "reason":"Update reviewed rules"
            }))
        );
    }

    #[test]
    fn settings_policy_requires_a_complete_unambiguous_selection() {
        for input in [
            json!({"policy_proposal_id":"proposal-1"}),
            json!({"policy_digest":"digest-1"}),
            json!({"policy":{ },"policy_proposal_id":"proposal-1","policy_digest":"digest-1"}),
            json!({"policy":null}),
        ] {
            assert!(matches!(
                policy_args(&input),
                Err(Fault::Rule("INVALID_INPUT", _))
            ));
        }
        assert_eq!(policy_args(&json!({"name":"New name"})).unwrap(), None);
    }

    #[test]
    fn settings_validate_cannot_change_the_owner_rule_switch() {
        let current = json!({"revision":7, "policy":{"agent_rule_changes":"allowed"}});
        let args = json!({"expected_revision":7,"name":"Change",
            "policy":{"agent_rule_changes":"owner_only"},"reason":"Close agent edits"});
        assert!(matches!(
            validate_settings(&current, &args),
            Err(Fault::Rule("HUMAN_CHANNEL_REQUIRED", _))
        ));
    }
}
