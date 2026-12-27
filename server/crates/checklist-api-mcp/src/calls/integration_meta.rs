use super::super::*;
use checklist_api_integrations::commands::CheckRunScopeKind as Sk;

pub(super) async fn attach_check_start_meta(mcp: &McpService, value: &mut Value, input: &Input) {
    let Some(op_id) = value["operation_id"]
        .as_str()
        .and_then(|s| Uuid::parse_str(s).ok())
    else {
        return;
    };
    let (scope, pid) = (input.args["scope"].as_str(), input.project.as_deref());
    let kind = match scope {
        Some("project") => Sk::Project,
        Some("global") => Sk::Global,
        _ => return,
    };
    let mut hit = find_observer_in(mcp, kind, pid, op_id).await;
    if hit.is_none() && kind == Sk::Project {
        hit = find_observer_in(mcp, Sk::Global, None, op_id).await;
    }
    if let Some((run_id, joined)) = hit {
        apply_check_start_meta(value, &run_id, joined, scope, pid);
    }
}

async fn find_observer_in(
    mcp: &McpService,
    kind: Sk,
    pid: Option<&str>,
    op_id: Uuid,
) -> Option<(String, bool)> {
    let s = mcp.core.config().store.integrations();
    let run = s.latest_check_run(kind, pid).await.ok()??;
    let obs = s.list_run_observers(&run.id).await.ok()?;
    let joined = obs.into_iter().find(|o| o.operation_id == op_id)?.joined;
    Some((run.id, joined))
}

pub(super) fn apply_check_start_meta(
    v: &mut Value,
    run_id: &str,
    joined: bool,
    scope: Option<&str>,
    pid: Option<&str>,
) {
    (v["run_id"], v["joined"]) = (json!(run_id), json!(joined));
    v["data"]["operation_id"] = v["operation_id"].clone();
    (v["data"]["run_id"], v["data"]["joined"]) = (json!(run_id), json!(joined));
    if let Some(s) = scope {
        v["data"]["scope"] = json!(s);
    }
    if let Some(p) = pid {
        v["data"]["project_id"] = json!(p);
    }
}
