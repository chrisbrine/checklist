//! Read-only worker skill diagnostics that the MCP stdio shim adds to `service_info` (CL-330;
//! split from `checklist-cli-host` by CL-686); never writes, changes permissions or starts runtimes. A local shim compares each host copy with the skill that
//! `python3 <installer> --status` uses: `CHECKLIST_SKILL_SOURCE`, else the checkout of the
//! installer a receipt records or of `/workspaces/checklist`; otherwise it is `unverified`.

mod classify;
mod host;
mod recovery;
mod tree;

use checklist_client_transport::mcp::{PROTOCOL, listing, rpc_error, tool_error};
use recovery::{Installer, host_context_instruction, overall_recovery};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use tree::{Expected, SKILL_NAME, receipt_installer};

const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");
/// The Checklist source checkout that Nalgrove containers mount.
const CONTAINER_CHECKOUT: &str = "/workspaces/checklist";
const HOSTS: [&str; 3] = ["claude", "codex", "gemini"];

#[derive(Clone, Copy)]
struct Contract<'a> {
    server_version: &'a str,
    mcp_protocol: &'a str,
}

impl Contract<'_> {
    fn to_json(self) -> Value {
        json!({"server_version": self.server_version, "mcp_protocol": self.mcp_protocol})
    }

    /// `<server_version>+<first 12 digest hex>`, as `scripts/skill_manifest.py` labels it.
    fn version_label(self, digest: &str) -> String {
        format!("{}+{}", self.server_version, &digest[..12])
    }

    /// The expected skill version, when known, and this contract, as a recovery names them.
    fn target(self, version: Option<&str>) -> String {
        let contract = format!("contract {}/{}", self.server_version, self.mcp_protocol);
        version.map_or_else(
            || contract.clone(),
            |version| format!("{version}, {contract}"),
        )
    }
}

pub fn is_service_info_call(request: &Result<Value, serde_json::Error>) -> bool {
    request.as_ref().is_ok_and(|request| {
        request["method"] == "tools/call" && request["params"]["name"] == "service_info"
    })
}

fn report(local_skills: bool, server_version: &str) -> Value {
    let contract = Contract {
        server_version,
        mcp_protocol: PROTOCOL,
    };
    let Some(home) = local_skills.then(user_home).flatten() else {
        return host_context_report(contract);
    };
    let source = std::env::var_os("CHECKLIST_SKILL_SOURCE").map(PathBuf::from);
    let checkouts = [Path::new(CONTAINER_CHECKOUT)];
    inspect(Path::new(&home), source.as_deref(), &checkouts, contract)
}

fn user_home() -> Option<std::ffi::OsString> {
    #[cfg(windows)]
    {
        std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME")
    }
}

/// A root container-host shim cannot read the container user's home.
fn host_context_report(contract: Contract<'_>) -> Value {
    json!({
        "skill": SKILL_NAME,
        "inspection": "unavailable_from_host_context",
        "server_contract": contract.to_json(),
        "expected_digest": null,
        "hosts": {},
        "recovery_instruction": host_context_instruction(CONTAINER_CHECKOUT, contract),
    })
}

fn inspect(
    home: &Path,
    configured: Option<&Path>,
    checkouts: &[&Path],
    contract: Contract<'_>,
) -> Value {
    let routes = HOSTS.map(|host| host::discover(host, home));
    let receipts = routes
        .iter()
        .filter_map(|route| receipt_installer(&route.target));
    let installer = Installer::locate(configured, receipts.collect(), checkouts);
    let expected = installer.source.as_deref().and_then(Expected::from_source);
    let rows = routes.map(|route| classify::inspect_route(&route, expected.as_ref(), contract));
    let version = expected
        .as_ref()
        .map(|expected| contract.version_label(&expected.digest));
    let target = contract.target(version.as_deref());
    let recovery = overall_recovery(&rows, &installer, contract, &target);
    let hosts: Map<String, Value> = HOSTS.map(String::from).into_iter().zip(rows).collect();
    json!({
        "skill": SKILL_NAME,
        "inspection": "local_home",
        "server_contract": contract.to_json(),
        "installer": installer.script,
        "expected_source": expected.as_ref().map(|expected| &expected.source),
        "expected_digest": expected.as_ref().map(|expected| &expected.digest),
        "expected_version": version,
        "all_available_current": recovery.is_none(),
        "recovery_instruction": recovery,
        "hosts": hosts,
    })
}

/// Answer `method` on a shim that has no verified channel: only `service_info` and the
/// connection status resource are available, each carrying `message` and the skill report.
pub fn disconnected(
    id: &Value,
    method: &str,
    params: &Value,
    local_skills: bool,
    message: &str,
) -> Value {
    let result = match method {
        "tools/list" => json!({"tools":[{
            "name":"service_info",
            "description":"Read limited Checklist connection status.",
            "inputSchema":{"type":"object","properties":{},"additionalProperties":false},
            "annotations":{"readOnlyHint":true,"openWorldHint":false}
        }]}),
        "resources/list" => json!({"resources":[{
            "uri":"checklist://service/status","name":"Checklist connection status","mimeType":"application/json"
        }]}),
        "resources/read" if params["uri"] == "checklist://service/status" => {
            let text = disconnected_status(local_skills, message).to_string();
            json!({"contents":[{"uri":params["uri"],"mimeType":"application/json","text":text}]})
        }
        "tools/call" if params["name"] == "service_info" => {
            let data = disconnected_status(local_skills, message);
            json!({"isError":false,"content":[{"type":"text","text":data.to_string()}],"structuredContent":data})
        }
        "tools/call" => return tool_error(id.clone(), "BROKER_REQUIRED", message, None),
        _ => return rpc_error(id.clone(), -32002, message),
    };
    json!({"jsonrpc":"2.0","id":id,"result":result})
}

fn disconnected_status(local_skills: bool, message: &str) -> Value {
    let worker_skill = report(local_skills, SERVER_VERSION);
    json!({"connected": false, "message": message, "worker_skill": worker_skill})
}

pub fn maybe_attach(reply: &mut Option<Value>, service_info: bool, local_skills: bool) {
    if service_info && let Some(reply) = reply {
        attach_to_service_info(reply, local_skills);
    }
}

fn attach_to_service_info(reply: &mut Value, local_skills: bool) {
    let structured = &reply["result"]["structuredContent"];
    if structured.get("worker_skill").is_some() {
        return;
    }
    let version = structured["version"].as_str().unwrap_or(SERVER_VERSION);
    let report = report(local_skills, version);
    listing::attach_to_result(reply, "worker_skill", report);
}

#[cfg(test)]
mod tests;
