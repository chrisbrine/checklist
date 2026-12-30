//! Binding-only `project_resolve` and shared `context_versions` reuse (CL-719).

use checklist_api_registry_core::RegistryCore;
use checklist_domain::identity::{Audience, Permission, identifier_valid};
use checklist_store_core::agent_actions::{AgentAction, LiveAgentActions};
use checklist_store_core::{AuthError, Error};
use checklist_store_projects::context::{applicable_decisions, pins};
use checklist_store_projects::context_versions::{self, TicketScope, VersionScope};
use checklist_store_projects::{ReadError, effective_policy, resolution};
use checklist_store_runtime::identity::Subject;
use serde_json::{Value, json};

pub(crate) async fn read_project_resolve(
    core: &RegistryCore,
    access: &str,
    args: &Value,
) -> Result<Value, ReadError> {
    let (explicit, full, known) = parse_resolve_args(args)?;
    let handle = core.config().identity.access_handle();
    if checklist_store_core::is_owner_token(access) {
        let (tx, _) = handle.scoped_snapshot(access, Audience::Owner).await?;
        tx.commit().await.map_err(Error::from)?;
        return Err(Error::InvalidInput.into());
    }
    if !access.starts_with("agent.access.") {
        return Err(AuthError::Unauthenticated.into());
    }
    let (mut tx, subject) = handle.scoped_snapshot(access, Audience::Agent).await?;
    let loaded = resolution::load_with_actions(&mut tx, subject.issuer_id(), explicit).await?;
    let mut out = loaded.resolution.value;
    out["detail_level"] = json!(if full { "full" } else { "scope" });
    if !full {
        tx.commit().await.map_err(Error::from)?;
        return Ok(out);
    }
    let res = loaded.resolution.selected;
    finish_full_resolve(core, tx, (&subject, &loaded.actions), res, known, out).await
}

async fn finish_full_resolve(
    core: &RegistryCore,
    mut tx: sqlx::Transaction<'static, sqlx::Postgres>,
    (subject, actions): (&Subject, &[LiveAgentActions]),
    selected: Option<(String, i64)>,
    known: Option<&Value>,
    mut out: Value,
) -> Result<Value, ReadError> {
    let Some((pid, grant)) = selected else {
        tx.commit().await.map_err(Error::from)?;
        out["projects"] = out["candidates"].clone();
        return Ok(out);
    };
    if !can_read_resolve(actions, &pid) {
        tx.commit().await.map_err(Error::from)?;
        out["projects"] = json!([]);
        return Ok(out);
    }
    let mut rows = checklist_store_projects::project_list(&mut tx, &[(pid.clone(), grant)]).await?;
    tx.commit().await.map_err(Error::from)?;
    if let Some(row) = rows.first_mut() {
        let ctx = version_resolved_project(core, row, &pid, (subject, grant), known)?;
        out["context_versions"] = ctx["context_versions"].clone();
        out["context_scope"] = json!({"project_id": pid, "kind": "work", "tag_ids": []});
        if let Some(u) = ctx.get("unchanged") {
            out["unchanged"] = u.clone();
        }
    }
    out["projects"] = json!(rows);
    Ok(out)
}

fn version_resolved_project(
    core: &RegistryCore,
    row: &mut Value,
    pid: &str,
    caller: (&Subject, i64),
    known: Option<&Value>,
) -> Result<Value, ReadError> {
    let mut ctx = json!({
        "brief": row["brief"].as_str().unwrap_or_default(),
        "pinned_decisions": applicable_decisions(pins(row)?, "work", &[])?,
        "policy": effective_policy(&row["policy"], "work"),
    });
    let (sub, grant) = caller;
    let binding = json!([
        core.config().store.identity().incarnation,
        sub.issuer_id(),
        sub.principal(),
        sub.generation(),
        sub.authority_epoch(),
        grant
    ]);
    let key = core.config().identity.context_version_key();
    let scope = VersionScope {
        binding: &binding,
        key: &key,
        now: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |e| e.as_secs() as i64),
    };
    let ticket = TicketScope {
        project: pid,
        kind: "work",
        tags: &[],
    };
    context_versions::apply(&scope, &ticket, &mut ctx, known)?;
    let obj = row.as_object_mut().ok_or(Error::Conflict)?;
    for (_, field) in context_versions::BLOCKS {
        match ctx.get(field) {
            Some(val) => {
                obj.insert(field.into(), val.clone());
            }
            None => {
                obj.remove(field);
            }
        }
    }
    obj.insert("context_versions".into(), ctx["context_versions"].clone());
    if let Some(u) = ctx.get("unchanged") {
        obj.insert("unchanged".into(), u.clone());
    }
    Ok(ctx)
}

fn parse_resolve_args(args: &Value) -> Result<(Option<&str>, bool, Option<&Value>), ReadError> {
    if args.get("root_path").is_some() || args.get("workspace_path").is_some() {
        return Err(Error::InvalidInput.into());
    }
    let bad =
        |f: &str, e: &str| ReadError::Rule("INVALID_INPUT", json!({"field": f, "expected": e}));
    let explicit = match args.get("project_id") {
        None | Some(Value::Null) => None,
        Some(Value::String(id)) if identifier_valid(id) => Some(id.as_str()),
        Some(_) => return Err(bad("project_id", "valid project identifier")),
    };
    let full = match args.get("detail_level") {
        None | Some(Value::Null) => false,
        Some(v) if v == "scope" => false,
        Some(v) if v == "full" => true,
        Some(_) => return Err(bad("detail_level", "scope or full")),
    };
    let known = args.get("context_versions");
    context_versions::validate_known(known)?;
    Ok((explicit, full, known))
}

fn can_read_resolve(actions: &[LiveAgentActions], pid: &str) -> bool {
    actions.iter().any(|live| {
        live.project == pid
            && ["worker", "reviewer"].iter().any(|&role| {
                live.permits(AgentAction {
                    method: "project_resolve",
                    role,
                    capability: "project_resolve",
                    permission: Permission::Read,
                })
            })
    })
}
