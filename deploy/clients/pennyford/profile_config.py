"""Pennyford uses the Linux container host and its own approved issuer per provider."""

import http.client
import json
import re
import ssl
from pathlib import Path
from uuid import UUID

SHARED = Path("/opt/fleet/ai-agents/shared")
FEED = SHARED / "bin/checklist"
RUN = SHARED / "run"
RELEASES = RUN / "checklist-relay"
CONFIG = Path("/etc/checklist-container-host")
STATE = Path("/var/lib/checklist-container-host")
PROJECTS = Path("/srv/ai/workspaces")
CLIENT = "/shared/run/checklist-relay/current/checklist"
MCP = {"type": "stdio", "command": CLIENT, "args": ["mcp", "--container"]}
HOST = "checklist.nalgrove.home.arpa"
CA = "/etc/fleet/ca.pem"
WORKER = sorted("""
    attachment_add attachment_list attachment_read attachment_read_release changes_list command_status
    message_ack message_send my_work project_create
    operation_get operation_wait project_list project_resolve project_workspace_bind service_info
    session_inbox task_context task_create task_edit task_get task_list work_checkpoint work_claim
    work_resume work_scope_adjust work_source_capture work_submit work_submit_prepare work_validate
""".split())
PROVIDERS = {
    "claude": ["/opt/agent-cli/lib/node_modules/@anthropic-ai/claude-code/bin/claude.exe"],
    "codex": ["/opt/agent-cli/lib/node_modules/@openai/codex/node_modules/"
              "@openai/codex-linux-x64/vendor/x86_64-unknown-linux-musl/bin/codex"],
    "gemini": ["/usr/local/bin/agy", "/home/agent/.local/bin/agy"],
}


def canonical(value):
    if not isinstance(value, str) or not UUID(value).int or str(UUID(value)) != value:
        raise ValueError("expected a canonical UUID")
    return value


def installation():
    """Use the native origin and Fleet CA. Never follow redirects or use the web login."""
    connection = http.client.HTTPSConnection(
        HOST, 8443, timeout=8, context=ssl.create_default_context(cafile=CA))
    try:
        connection.request("GET", "/v1/service")
        response = connection.getresponse()
        if response.status != 200:
            raise ValueError(f"Checklist service returned HTTP {response.status}")
        data = json.loads(response.read(1024 * 1024))["data"]
        return {key: canonical(data[key]) for key in ("server_id", "incarnation")}
    finally:
        connection.close()


def projects(pairs):
    if not 1 <= len(pairs) <= 32:
        raise ValueError("expected 1 to 32 approved project folders")
    result = {}
    for pair in pairs:
        slug, _, project = pair.partition("=")
        if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]{0,254}", slug) or slug in result:
            raise ValueError("expected distinct top-level workspace names")
        folder = PROJECTS / slug
        if folder.resolve(strict=True) != folder or not folder.is_dir():
            raise ValueError("expected a local workspace directory without symlinks")
        result[slug] = canonical(project)
    return result


def issuer(kind):
    return f"pennyford-t3code-{kind}"


def host_config(profile, directory, digest):
    paths = [f"/workspaces/{slug}" for slug in profile["projects"]]
    providers = profile["providers"]
    return {
        "socket": str(RUN / "checklist-host.sock"),
        "shim_path": str(directory / "checklist"),
        "shim_sha256": digest,
        "uid": 1000, "gid": 1000,
        "providers": [{"kind": kind, "path": path}
                      for kind in providers for path in PROVIDERS[kind]],
        "issuers": [{"name": issuer(kind), "container": "t3code", "provider": kind,
                     "workspaces": paths, "codex_shared_app_server": kind == "codex"}
                    for kind in providers],
    }


def pairing(profile, provider, digest):
    """Non-secret input to Fleet's existing provision.py. This grants no access."""
    name = issuer(provider)
    workspaces = []
    for slug, project in profile["projects"].items():
        workspaces.append({
            "path": f"/workspaces/{slug}", "host_path": str(PROJECTS / slug),
            "workspace_id": f"{name}-{slug}", "root_ref": f"pennyford-{slug}",
            "project_id": project,
        })
    return {
        "mode": "container", "checklist": str(FEED), "checklist_sha256": digest,
        "state_dir": f"/var/lib/checklist-agent-broker/{name}/state",
        "provision_path": str(STATE / name / "machine.json"),
        "origin": f"https://{HOST}:8443", "installation": profile["installation"],
        "ca_path": CA, "issuer_id": name, "native_installation": name,
        "provider": provider, "permission": "write", "capabilities": profile["capabilities"],
        "workspaces": workspaces,
    }
