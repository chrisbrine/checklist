//! Binding-only `project_resolve` and shared `context_versions` reuse (CL-719).

use super::super::super::Registry;
use checklist_domain::identity::{Audience, Digest, Permission, identifier_valid};
use checklist_store_core::agent_actions::{AgentAction, LiveAgentActions, workflow_actions};
use checklist_store_core::{AuthError, Error, Identity};
use checklist_store_projects::context::{applicable_decisions, array, pins};
use checklist_store_projects::context_versions::{self, TicketScope, VersionScope};
use checklist_store_projects::{ReadError, effective_policy, resolution};
use checklist_store_runtime::identity::Subject;
use serde_json::{Value, json};

pub(super) async fn read_project_resolve(
    reg: &Registry,
    access: &str,
    args: &Value,
) -> Result<Value, ReadError> {
    let (explicit, full, known) = parse_resolve_args(args)?;
    let handle = reg.0.config.identity.access_handle();
    if access.starts_with("owner.access.") {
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
    finish_full_resolve(reg, tx, (&subject, &loaded.actions), res, known, out).await
}

async fn finish_full_resolve(
    reg: &Registry,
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
        let ctx = version_resolved_project(reg, row, &pid, (subject, grant), known)?;
        out["context_versions"] = ctx["context_versions"].clone();
        out["context_scope"] = json!({"project_id": pid, "kind": "work", "tag_ids": []});
        if let Some(u) = ctx.get("unchanged") {
            out["unchanged"] = u.clone();
        }
    }
    out["projects"] = json!(rows);
    Ok(out)
}

pub(super) async fn read_versioned_workflow(
    reg: &Registry,
    access: &str,
    project: Option<&str>,
    method: &'static str,
    args: &Value,
) -> Result<Value, ReadError> {
    let mut cold = args.clone();
    if let Some(fields) = cold.as_object_mut() {
        fields.remove("context_versions");
    }
    let id_svc = &reg.0.config.identity;
    let mut res = id_svc
        .workflow_read_with_cursor(access, project, method, &cold, Some(&reg.0.cursor))
        .await?;
    if res.get("project").is_none() {
        return Ok(res);
    }
    let pid = res["project_id"]
        .as_str()
        .ok_or(Error::Conflict)?
        .to_owned();
    let actions = workflow_actions(method);
    let (sub, _, grant) = id_svc
        .access_handle()
        .authorize_project_actions(access, &pid, &actions)
        .await?;
    let known = args.get("context_versions");
    if method == "task_context" {
        let kind = res["task"]["kind"].as_str().unwrap_or("work").to_owned();
        let tags = array(&res["task"], "tag_ids")?.to_vec();
        apply_versions(
            reg,
            &pid,
            (&kind, &tags),
            (&sub, grant),
            &mut res["project"],
            known,
        )?;
    } else {
        apply_resume_versions(reg, &pid, (&sub, grant), &mut res, known)?;
    }
    Ok(res)
}

fn apply_resume_versions(
    reg: &Registry,
    pid: &str,
    caller: (&Subject, i64),
    res: &mut Value,
    known: Option<&Value>,
) -> Result<(), ReadError> {
    let (kind, tags) = if res["mode"] == "ticket" {
        let k = res["target"]["task_kind"]
            .as_str()
            .unwrap_or("work")
            .to_owned();
        (k, array(&res["target"], "tag_ids")?.to_vec())
    } else {
        ("triage".to_owned(), Vec::new())
    };
    let pins = res
        .as_object_mut()
        .and_then(|o| o.remove("relevant_decisions"))
        .unwrap_or_else(|| json!([]));
    res["project"]["pinned_decisions"] = pins;
    apply_versions(reg, pid, (&kind, &tags), caller, &mut res["project"], known)?;
    if let Some(p) = res["project"]
        .as_object_mut()
        .and_then(|o| o.remove("pinned_decisions"))
    {
        res["relevant_decisions"] = p;
    }
    Ok(())
}

fn version_resolved_project(
    reg: &Registry,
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
    apply_versions(reg, pid, ("work", &[]), caller, &mut ctx, known)?;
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

fn apply_versions(
    reg: &Registry,
    pid: &str,
    (kind, tags): (&str, &[Value]),
    (sub, grant): (&Subject, i64),
    ctx: &mut Value,
    known: Option<&Value>,
) -> Result<(), ReadError> {
    let id = reg.0.config.store.identity();
    let key = version_key(&reg.0.config.cursor_key, id);
    let binding = json!([
        id.incarnation,
        sub.issuer_id(),
        sub.principal(),
        sub.generation(),
        sub.authority_epoch(),
        grant
    ]);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |e| e.as_secs() as i64);
    let scope = VersionScope {
        binding: &binding,
        key: &key,
        now,
    };
    let ticket = TicketScope {
        project: pid,
        kind,
        tags,
    };
    Ok(context_versions::apply(&scope, &ticket, ctx, known)?)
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

fn version_key(cursor_key: &[u8; 32], id: Identity) -> [u8; 32] {
    let mut input = Vec::with_capacity(96);
    input.extend_from_slice(b"checklist:shared-context-version-key:v1\0");
    input.extend_from_slice(id.server_id.as_bytes());
    input.extend_from_slice(id.incarnation.as_bytes());
    input.extend_from_slice(cursor_key);
    Digest::hash(&input)
        .as_bytes()
        .try_into()
        .expect("SHA-256 key length")
}
