"""Verify Fleet's mounted registry and exact per-provider stdio launch settings."""

import json
import os

import profile_config as profile
import release

# Execute as the container user. Never send private provider settings to the host.
CHECK = """
import json, sys, tomllib
from pathlib import Path

def matches(path, table, expected):
    try:
        text = (Path.home() / path).read_text()
        data = tomllib.loads(text) if path.endswith(".toml") else json.loads(text)
        return data[table].get("checklist") == expected
    except (OSError, ValueError, KeyError, AttributeError, TypeError):
        return False

expected = json.loads(sys.argv[1])
stdio = {k:v for k,v in expected.items() if k != "type"} if expected else None
ok = (matches(".claude.json", "mcpServers", expected)
      and matches(".codex/config.toml", "mcp_servers", stdio)
      and matches(".gemini/config/mcp_config.json", "mcpServers", stdio))
print("yes" if ok else "no")
"""


def overwrite(handle, content):
    # Fleet bind-mounts this single file. Preserve its inode.
    handle.seek(0)
    handle.write(content)
    handle.truncate()
    handle.flush()
    os.fsync(handle.fileno())


class Registry:
    def __init__(self, path, docker):
        self.path = path
        self.docker = docker

    def inspect(self):
        release.protected(self.path)
        servers = json.loads(self.path.read_bytes())["mcpServers"]
        if "checklist" in servers and servers["checklist"] != profile.MCP:
            raise ValueError("refusing to replace a different Checklist registration")
        return "checklist" in servers

    def edit(self, add):
        release.protected(self.path)
        with self.path.open("r+b") as handle:
            original = handle.read()
            data = json.loads(original)
            servers = data["mcpServers"]
            if "checklist" in servers and servers["checklist"] != profile.MCP:
                raise ValueError("Checklist registration changed during activation")
            if add == ("checklist" in servers):
                return
            if add:
                servers["checklist"] = profile.MCP
            else:
                servers.pop("checklist")
            try:
                overwrite(handle, (json.dumps(data, indent=2) + "\n").encode())
            except OSError:
                overwrite(handle, original)
                raise

    def matches(self, expected):
        return self.docker("python3", "-IB", "-c", CHECK, json.dumps(expected)) == b"yes"

    def register(self, add=True, *, force=False):
        self.edit(add)
        expected = profile.MCP if add else None
        mounted = self.docker("jq", "-c", ".mcpServers.checklist", "/shared/mcp.json")
        if json.loads(mounted) != expected:
            raise RuntimeError("stale MCP file mount, reload T3 during maintenance")
        if force or not self.matches(expected):
            self.docker("fleet-agent", "sync-mcp", timeout=420)
            if not self.matches(expected):
                raise RuntimeError("Checklist registration did not reach all provider settings")
