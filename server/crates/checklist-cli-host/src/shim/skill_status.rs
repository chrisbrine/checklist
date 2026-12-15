//! Read-only worker skill availability and contract drift diagnostics (CL-330).
//!
//! Never writes files, creates directories, changes permissions, or starts runtimes.

mod host;
mod tree;

use checklist_client::commands::mcp::{PROTOCOL, rpc_error, tool_error};
use host::inspect_host;
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use tree::{SKILL_NAME, tree_files, tree_hash};

const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");

pub(super) struct Spec<'a> {
    pub(super) server_version: &'a str,
    pub(super) mcp_protocol: &'a str,
    pub(super) expected_digest: Option<&'a str>,
    pub(super) expected_version: Option<&'a str>,
    pub(super) source_hint: &'a str,
}

impl Spec<'_> {
    fn cmd_and_target(&self) -> (String, String) {
        let cmd = format!(
            "python3 script/install_skill.py --apply --source {}",
            self.source_hint
        );
        let label = self.expected_version.unwrap_or(self.server_version);
        let target = format!(
            "{label}, contract {}/{}",
            self.server_version, self.mcp_protocol
        );
        (cmd, target)
    }
}

pub(super) struct RowState<'a>(
    pub(super) &'a str,
    pub(super) &'a str,
    pub(super) bool,
    pub(super) bool,
    pub(super) &'a str,
);

pub(super) fn is_service_info_call(request: &Value) -> bool {
    request["method"] == "tools/call" && request["params"]["name"] == "service_info"
}

pub(super) fn report(local_skills: bool, server_version: &str) -> Value {
    let env_path = |key| {
        local_skills
            .then(|| std::env::var_os(key).map(PathBuf::from))
            .flatten()
    };
    let (home, source) = (env_path("HOME"), env_path("CHECKLIST_SKILL_SOURCE"));
    inspect(home.as_deref(), source.as_deref(), server_version, PROTOCOL)
}

pub(super) fn inspect(
    home: Option<&Path>,
    source: Option<&Path>,
    server_version: &str,
    mcp_protocol: &str,
) -> Value {
    let contract = json!({"server_version": server_version, "mcp_protocol": mcp_protocol});
    let Some(home) = home else {
        return json!({
            "skill": SKILL_NAME,
            "inspection": "unavailable_from_host_context",
            "server_contract": contract,
            "expected_digest": null,
            "hosts": {},
            "recovery_instruction": "Run `python3 script/install_skill.py --status` in your workspace environment to inspect per-host skill availability and contract drift."
        });
    };
    let expected_digest = source.and_then(|src| tree_files(src).ok().map(|f| tree_hash(&f)));
    let expected_version = expected_digest
        .as_deref()
        .map(|d| format!("{server_version}+{}", &d[..12]));
    let spec = Spec {
        server_version,
        mcp_protocol,
        expected_digest: expected_digest.as_deref(),
        expected_version: expected_version.as_deref(),
        source_hint: source
            .and_then(|p| p.to_str())
            .unwrap_or("skills/checklist"),
    };
    let claude = inspect_host(
        "claude",
        home,
        &home.join(".claude/skills/checklist"),
        &spec,
    );
    let codex = inspect_host("codex", home, &home.join(".agents/skills/checklist"), &spec);
    let gemini = inspect_host(
        "gemini",
        home,
        &home.join(".gemini/config/skills/checklist"),
        &spec,
    );
    let recovery = overall_recovery(&[&claude, &codex, &gemini], &spec);
    json!({
        "skill": SKILL_NAME,
        "inspection": "local_home",
        "server_contract": contract,
        "expected_digest": expected_digest,
        "expected_version": expected_version,
        "all_available_current": recovery.is_none(),
        "recovery_instruction": recovery,
        "hosts": {"claude": claude, "codex": codex, "gemini": gemini},
    })
}

pub(super) fn disconnected(
    id: &Value,
    method: &str,
    params: &Value,
    local_skills: bool,
    message: &str,
) -> Value {
    let data = json!({"connected":false,"message":message,"worker_skill":report(local_skills, SERVER_VERSION)});
    let result = match method {
        "tools/list" => {
            json!({"tools":[{"name":"service_info","description":"Read limited Checklist connection status.","inputSchema":{"type":"object","properties":{},"additionalProperties":false},"annotations":{"readOnlyHint":true,"openWorldHint":false}}]})
        }
        "resources/list" => {
            json!({"resources":[{"uri":"checklist://service/status","name":"Checklist connection status","mimeType":"application/json"}]})
        }
        "resources/read" if params["uri"] == "checklist://service/status" => {
            json!({"contents":[{"uri":params["uri"],"mimeType":"application/json","text":data.to_string()}]})
        }
        "tools/call" if params["name"] == "service_info" => {
            json!({"isError":false,"content":[{"type":"text","text":data.to_string()}],"structuredContent":data})
        }
        "tools/call" => return tool_error(id.clone(), "BROKER_REQUIRED", message, None),
        _ => return rpc_error(id.clone(), -32002, message),
    };
    json!({"jsonrpc":"2.0","id":id,"result":result})
}

pub(super) fn maybe_attach(reply: &mut Option<Value>, service_info: bool, local_skills: bool) {
    if service_info && let Some(reply) = reply {
        attach_to_service_info(reply, local_skills);
    }
}

pub(super) fn attach_to_service_info(reply: &mut Value, local_skills: bool) {
    if reply["result"]["isError"] == true {
        return;
    }
    let Some(structured) = reply["result"]["structuredContent"].as_object_mut() else {
        return;
    };
    if structured.contains_key("worker_skill") {
        return;
    }
    let ver = structured
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or(SERVER_VERSION)
        .to_owned();
    structured.insert("worker_skill".into(), report(local_skills, &ver));
    let updated = Value::Object(structured.clone()).to_string();
    if let Some(first) = reply["result"]["content"].get_mut(0)
        && first["type"] == "text"
        && first["text"]
            .as_str()
            .is_some_and(|t| serde_json::from_str::<Value>(t).is_ok_and(|v| v.is_object()))
    {
        first["text"] = Value::String(updated);
    }
}

pub(super) fn finish_row(
    mut row: Map<String, Value>,
    state: RowState<'_>,
    spec: &Spec<'_>,
) -> Value {
    let RowState(status, availability, discoverable, contract_match, reason) = state;
    let recovery = recovery_for(status, row["path"].as_str().unwrap_or(""), spec);
    row.extend([
        ("status".into(), json!(status)),
        ("availability".into(), json!(availability)),
        ("discoverable".into(), json!(discoverable)),
        ("contract_match".into(), json!(contract_match)),
        ("reason".into(), json!(reason)),
        ("recovery_instruction".into(), json!(recovery)),
    ]);
    Value::Object(row)
}

fn recovery_for(status: &str, path: &str, spec: &Spec<'_>) -> Option<String> {
    if status == "current" {
        return None;
    }
    let (cmd, target) = spec.cmd_and_target();
    Some(match status {
        "unavailable" => format!(
            "Configure Gemini/Antigravity (~/.gemini/config) on this host, then run `{cmd}`; no runtime was started and no permissions were changed."
        ),
        "locally_modified" => format!(
            "Review local edits in {path}, move or merge them, then run `{cmd}` to restore ({target})."
        ),
        "foreign" | "unreadable_receipt" | "unreadable" | "symlinked" => format!(
            "Inspect unmanaged entry at {path} (move to Trash if replacing), then run `{cmd}`."
        ),
        _ => format!("Run `{cmd}` to install the matching Checklist skill ({target})."),
    })
}

fn overall_recovery(rows: &[&Value], spec: &Spec<'_>) -> Option<String> {
    let (mut updates, mut blocked) = (Vec::new(), Vec::new());
    for row in rows.iter().filter(|r| r["route_available"] == true) {
        let status = row["status"].as_str().unwrap_or("");
        if matches!(status, "missing" | "stale" | "unmanaged") {
            updates.push(row["host"].as_str().unwrap_or(""));
        } else if row["contract_match"] != true {
            blocked.push((status, row["path"].as_str().unwrap_or("")));
        }
    }
    if updates.is_empty() {
        return blocked.first().and_then(|(s, p)| recovery_for(s, p, spec));
    }
    let (cmd, target) = spec.cmd_and_target();
    if blocked.is_empty() {
        return Some(format!(
            "Run `{cmd}` to install the matching Checklist skill ({target}) for {}.",
            updates.join(", ")
        ));
    }
    let paths: Vec<&str> = blocked.iter().map(|(_, p)| *p).collect();
    Some(format!(
        "Run `{cmd}` to update {} ({target}), and review unmanaged or local edits in {}.",
        updates.join(", "),
        paths.join(", ")
    ))
}

#[cfg(test)]
mod tests;
