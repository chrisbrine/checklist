use super::*;

pub(in crate::projects) async fn edit(
    db: &mut PgConnection,
    pid: &str,
    current: Value,
    args: &Value,
    method: &str,
    effects: &mut Effects<'_>,
) -> CommandResult {
    let (name, prefix) = identity(&current, args, effects.actor.proof.is_some())?;
    let mut archived = current["archived"] == true;
    if method == "project_archive" {
        archived = args["archived"].as_bool().unwrap_or(true);
        if archived && current["archived"] != true {
            require_no_active_work(db, pid).await?;
        }
    }
    unchanged_context(&current, args)?;
    let patch = patch(args)?;
    let settings_changed = effects.hooks.settings_changed(args)?;
    let rev = persist(
        db,
        pid,
        ProjectPatch {
            name,
            prefix,
            archived,
            details: patch,
            bump_project: true,
            bump_settings: settings_changed,
            context_revision: None,
        },
    )
    .await?;
    effects.hooks.apply_settings(db, pid, args).await?;
    let updated = project(db, pid).await?;
    let mut data = json!({"origin":effects.actor.origin()});
    if let Some(reason) = args.get("reason") {
        let reason = string(reason, 4000, true)?;
        if !reason.trim().is_empty() {
            data["reason"] = json!(reason);
        }
    }
    effects.events.push(
        effects
            .actor
            .event(pid, (pid, "project"), "project_updated", rev, data),
    );
    Ok(updated)
}

pub(super) struct ProjectPatch<'a> {
    pub name: &'a str,
    pub prefix: &'a str,
    pub archived: bool,
    pub details: Value,
    pub bump_project: bool,
    pub bump_settings: bool,
    pub context_revision: Option<i64>,
}

pub(super) async fn persist(
    db: &mut PgConnection,
    project: &str,
    patch: ProjectPatch<'_>,
) -> Result<i64, Error> {
    let was_archived: bool =
        sqlx::query_scalar("SELECT archived FROM checklist.projects WHERE id=$1 FOR UPDATE")
            .bind(project)
            .fetch_one(&mut *db)
            .await?;
    let revision: i64 = sqlx::query_scalar(
        "UPDATE checklist.projects SET name=$2, key_prefix=$3, archived=$4,
        updated_at=statement_timestamp(), details=details || $5,
        revision=revision+CASE WHEN $6 THEN 1 ELSE 0 END,
        settings_revision=settings_revision+CASE WHEN $7 THEN 1 ELSE 0 END,
        context_revision=COALESCE($8,context_revision)
        WHERE id=$1 RETURNING revision::bigint",
    )
    .bind(project)
    .bind(patch.name)
    .bind(patch.prefix)
    .bind(patch.archived)
    .bind(patch.details)
    .bind(patch.bump_project)
    .bind(patch.bump_settings)
    .bind(patch.context_revision)
    .fetch_one(&mut *db)
    .await?;
    // A restored project joins every live web reader, as a new one does (CL-591).
    if was_archived && !patch.archived {
        super::grant_browser_readers(db, project).await?;
    }
    Ok(revision)
}

pub(super) fn identity<'a>(
    current: &'a Value,
    args: &'a Value,
    owner: bool,
) -> Result<(&'a str, &'a str), Fault> {
    revision(args, current["revision"].as_i64().ok_or(Error::Conflict)?)?;
    if args.get("root_path").is_some() {
        return Err(Fault::code(if owner {
            "FILE_ACCESS_REQUIRED"
        } else {
            "HUMAN_CHANNEL_REQUIRED"
        }));
    }
    let name = match args.get("name") {
        Some(value) => string(value, 200, false)?,
        None => string(&current["name"], 200, false)?,
    };
    let prefix = match args.get("key_prefix") {
        Some(value) => {
            let raw = string(value, 12, false)?;
            if key_prefix(raw).as_deref() != Some(raw) {
                return Err(Fault::code("INVALID_INPUT"));
            }
            raw
        }
        None => string(&current["key_prefix"], 12, false)?,
    };

    Ok((name, prefix))
}
pub(super) fn patch(args: &Value) -> Result<Value, Fault> {
    let mut patch = json!({});
    presentation(args, &mut patch)?;
    if let Some(view) = args.get("default_view") {
        if view.as_object().map_or(0, |fields| fields.len()) != 2
            || !matches!(view["group_by"].as_str(), Some("none" | "status" | "epic"))
            || !matches!(
                view["order_by"].as_str(),
                Some("manual" | "priority" | "updated_desc")
            )
        {
            return Err(Fault::code("INVALID_INPUT"));
        }
        patch["default_view"] = view.clone();
    }
    if let Some(defaults) = args.get("capture_defaults") {
        validate_capture_defaults(defaults)?;
        patch["capture_defaults"] = defaults.clone();
    }

    Ok(patch)
}
fn presentation(args: &Value, patch: &mut Value) -> Result<(), Fault> {
    for (field, choices) in [
        (
            "icon",
            &[
                "folder",
                "checklist",
                "gamecontroller",
                "app",
                "leaf",
                "tram",
                "sparkles",
                "hammer",
                "moon.stars",
                "film",
            ][..],
        ),
        (
            "accent",
            &[
                "system", "teal", "blue", "purple", "orange", "green", "pink",
            ],
        ),
        ("alert_override", &["inherit", "needs_you", "quiet"]),
    ] {
        if let Some(value) = args.get(field) {
            if !value.as_str().is_some_and(|s| choices.contains(&s)) {
                return Err(Fault::code("INVALID_INPUT"));
            }
            patch[field] = value.clone();
        }
    }

    Ok(())
}
fn unchanged_context(current: &Value, args: &Value) -> Result<(), Fault> {
    for (field, default) in [("brief", json!("")), ("pinned_decisions", json!([]))] {
        if let Some(value) = args.get(field) {
            match field {
                "brief" => {
                    string(value, 65_536, true)?;
                }
                _ if !value.is_array() => return Err(Fault::code("INVALID_INPUT")),
                _ => (),
            }
            if value != current.get(field).unwrap_or(&default) {
                return Err(Fault::Rule(
                    "CONTEXT_CHANGE_UNAVAILABLE",
                    json!({"field":field}),
                ));
            }
        }
    }

    Ok(())
}
