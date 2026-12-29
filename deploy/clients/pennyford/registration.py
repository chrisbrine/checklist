"""Verify Fleet's mounted registry and exact per-provider stdio launch settings."""

import json
import os
import uuid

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
stdio = {k: v for k, v in expected.items() if k != "type"} if expected else None
checks = {
    "claude": (".claude.json", "mcpServers", expected),
    "codex": (".codex/config.toml", "mcp_servers", stdio),
    "gemini": (".gemini/config/mcp_config.json", "mcpServers", stdio),
}
selected = json.loads(sys.argv[2]) if len(sys.argv) > 2 else list(checks)
ok = bool(selected) and all(
    name in checks and matches(*checks[name]) for name in selected
)
print("yes" if ok else "no")
"""


def overwrite(handle, content):
    # Fleet bind-mounts this single file. Preserve its inode.
    handle.seek(0)
    handle.write(content)
    handle.truncate()
    handle.flush()
    os.fsync(handle.fileno())


def write_backup(path, content):
    """Write an atomic fsynced backup sibling before overwriting the bind-mounted file."""
    backup = path.with_name(f".{path.name}.bak")
    stage = path.with_name(f".{path.name}.bak-{uuid.uuid4().hex}")
    fd = os.open(stage, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
    replaced = False
    try:
        try:
            handle = os.fdopen(fd, "wb")
        except BaseException:
            os.close(fd)
            raise
        with handle:
            os.fchmod(handle.fileno(), 0o600)
            handle.write(content)
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(stage, backup)
        replaced = True
    finally:
        if not replaced:
            try:
                os.unlink(stage)
            except FileNotFoundError:
                pass
    release.fsync_dir(path.parent)
    return backup


class Registry:
    def __init__(self, path, docker, providers=None):
        selected = list(dict.fromkeys(profile.PROVIDERS if providers is None else providers))
        if not selected or any(name not in profile.PROVIDERS for name in selected):
            raise ValueError("expected a non-empty subset of known providers")
        self.path = path
        self.docker = docker
        self.providers = selected

    def inspect(self):
        release.protected(self.path)
        servers = json.loads(self.path.read_bytes())["mcpServers"]
        if "checklist" in servers and servers["checklist"] != profile.MCP:
            raise ValueError("refusing to replace a different Checklist registration")
        return "checklist" in servers

    def check_mount(self):
        """Confirm container /shared/mcp.json points to the live host inode before mutating."""
        release.protected(self.path)
        expected_inode = self.path.stat().st_ino
        mounted_inode = self.docker("stat", "-c", "%i", "/shared/mcp.json")
        if mounted_inode != str(expected_inode).encode():
            raise RuntimeError("stale MCP file mount, reload T3 during maintenance")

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
            write_backup(self.path, original)
            try:
                overwrite(handle, (json.dumps(data, indent=2) + "\n").encode())
            except OSError:
                overwrite(handle, original)
                raise

    def matches(self, expected):
        return self.docker(
            "python3", "-IB", "-c", CHECK, json.dumps(expected), json.dumps(self.providers)
        ) == b"yes"

    def register(self, add=True, *, force=False, checked_mount=False):
        if not checked_mount:
            self.check_mount()
        self.edit(add)
        expected = profile.MCP if add else None
        mounted = self.docker("jq", "-c", ".mcpServers.checklist", "/shared/mcp.json")
        if json.loads(mounted) != expected:
            raise RuntimeError("stale MCP file mount, reload T3 during maintenance")
        if force or not self.matches(expected):
            self.docker("fleet-agent", "sync-mcp", timeout=420)
            if not self.matches(expected):
                raise RuntimeError("Checklist registration did not reach all provider settings")
