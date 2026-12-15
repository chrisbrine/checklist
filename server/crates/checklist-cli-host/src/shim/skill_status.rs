//! Read-only worker skill diagnostics for `service_info` (CL-330); never writes, changes
//! permissions or starts runtimes. A local shim compares each host copy with the skill that
//! `python3 <installer> --status` uses: `CHECKLIST_SKILL_SOURCE`, else the checkout of the
//! installer a receipt records or of `/workspaces/checklist`; otherwise it is `unverified`.

mod classify;
mod host;
mod recovery;
mod tree;

use checklist_client::commands::mcp::{PROTOCOL, rpc_error, tool_error};
use recovery::{Installer, host_context_instruction, overall_recovery};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use tree::{Expected, SKILL_NAME, receipt_installer};

const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");
/// The Checklist source checkout that Nalgrove containers mount.
const CONTAINER_CHECKOUT: &str = "/workspaces/checklist";
const HOSTS: [&str; 3] = ["claude", "codex", "gemini"];

#[derive(Clone, Copy)]
pub(super) struct Contract<'a> {
    pub(super) server_version: &'a str,
    pub(super) mcp_protocol: &'a str,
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

pub(super) fn is_service_info_call(request: &Result<Value, serde_json::Error>) -> bool {
    request.as_ref().is_ok_and(|request| {
        request["method"] == "tools/call" && request["params"]["name"] == "service_info"
    })
}

pub(super) fn report(local_skills: bool, server_version: &str) -> Value {
    let contract = Contract {
        server_version,
        mcp_protocol: PROTOCOL,
    };
    let Some(home) = local_skills.then(|| std::env::var_os("HOME")).flatten() else {
        return host_context_report(contract);
    };
    let source = std::env::var_os("CHECKLIST_SKILL_SOURCE").map(PathBuf::from);
    let checkouts = [Path::new(CONTAINER_CHECKOUT)];
    inspect(Path::new(&home), source.as_deref(), &checkouts, contract)
}

/// A root container-host shim cannot read the container user's home.
pub(super) fn host_context_report(contract: Contract<'_>) -> Value {
    json!({
        "skill": SKILL_NAME,
        "inspection": "unavailable_from_host_context",
        "server_contract": contract.to_json(),
        "expected_digest": null,
        "hosts": {},
        "recovery_instruction": host_context_instruction(CONTAINER_CHECKOUT),
    })
}

pub(super) fn inspect(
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
    let recovery = overall_recovery(&rows, &installer, &target);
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

pub(super) fn disconnected(id: &Value, method: &str, params: &Value, local_skills: bool) -> Value {
    let message = super::DISCONNECTED;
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
    let version = structured
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or(SERVER_VERSION)
        .to_owned();
    structured.insert("worker_skill".into(), report(local_skills, &version));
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

#[cfg(test)]
mod tests;
