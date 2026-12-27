"""Run as root on the Linux Docker host, including Ubuntu under WSL2."""

import argparse
import fcntl
import json
import os
from pathlib import Path
import subprocess
import sys
import time

# The installed version runs with -I. Only the root-installed modules are local.
sys.path.insert(0, str(Path(__file__).resolve().parent))
import profile_config as profile
import release

KIT = Path("/opt/fleet/pennyford")
UNIT = "checklist-container-host.service"
SETTINGS = profile.CONFIG / "profile.json"
DOCKER = ["/usr/bin/docker", "exec", "--user", "1000:1000"]


def command(*args, timeout=20):
    result = subprocess.run(args, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                            check=True, timeout=timeout)
    return result.stdout.strip()


class Service:
    def __init__(self, settings):
        slug, self.project = next(iter(settings["projects"].items()))
        self.workspace = "/workspaces/" + slug
        self.identity = settings["installation"]

    def stop(self):
        command("systemctl", "stop", UNIT)

    def restart(self):
        previous = socket_generation()
        command("systemctl", "restart", UNIT)
        self.ready(previous)

    def ensure_running(self):
        state = command("systemctl", "show", "--property=ActiveState", "--value", UNIT)
        if state != b"active" or not all(path.is_socket() for path in sockets()):
            self.restart()

    def ready(self, previous=None):
        for _ in range(100):
            generation = socket_generation()
            if generation and generation != previous:
                break
            time.sleep(0.1)
        else:
            raise RuntimeError("missing Checklist host sockets")
        command("systemctl", "is-active", "--quiet", UNIT)
        # Exercise real container admission and the paired HTTPS connection.
        reply = command(*DOCKER, "--workdir", self.workspace, "t3code",
                        profile.CLIENT, "connect", timeout=45)
        data = json.loads(reply)
        if any(data.get(key) != value for key, value in self.identity.items()):
            raise RuntimeError("unexpected Checklist installation")
        if data.get("caller", {}).get("home_project_id") != self.project:
            raise RuntimeError("unexpected Checklist home project")


def sockets():
    return [profile.RUN / f"checklist-host{suffix}.sock" for suffix in ("", "-ro", "-integration")]


def socket_generation():
    # A stopped host may leave its socket files behind until the new bind.
    try:
        if all(path.is_socket() for path in sockets()):
            return sockets()[-1].stat().st_ctime_ns
    except FileNotFoundError:
        pass
    return None


def prepare(args):
    release.verify(profile.FEED, args.pin)
    settings = {"projects": profile.projects(args.project),
                "providers": list(dict.fromkeys(args.provider or profile.PROVIDERS)),
                "installation": profile.installation(),
                "capabilities": ["full"] if args.full_agent else profile.WORKER}
    if SETTINGS.exists():
        raise ValueError("profile already configured, keep the existing issuer identities")
    profile.CONFIG.mkdir(mode=0o700, exist_ok=True)
    release.protected(profile.CONFIG, directory=True)
    for kind in settings["providers"]:
        item = profile.pairing(settings, kind, args.pin)
        for field in ("provision_path", "state_dir"):
            directory = Path(item[field])
            if field == "provision_path":
                directory = directory.parent
            directory.mkdir(mode=0o700, parents=True, exist_ok=True)
            release.protected(directory, directory=True)
        release.private_json(profile.CONFIG / f"{kind}.json", item)
    release.private_json(SETTINGS, settings)
    print("Prepared pairing inputs. Each selected issuer still needs signed approval.")


def enrolled(settings):
    for kind in settings["providers"]:
        path = profile.STATE / profile.issuer(kind) / "machine.json"
        release.protected(path)
        if path.stat().st_mode & 0o777 != 0o600 or path.parent.stat().st_mode & 0o777 != 0o700:
            raise ValueError("machine state must remain private")
    if profile.installation() != settings["installation"]:
        raise ValueError("server identity changed, review the enrollment before updating")


def merge_mcp(data):
    servers = data["mcpServers"]
    if "checklist" in servers and servers["checklist"] != profile.MCP:
        raise ValueError("refusing to replace a different Checklist registration")
    servers["checklist"] = profile.MCP
    return data


def register():
    # Fleet mounts this single file. Preserve its inode, including after kit refresh.
    path = KIT / "mcp.json"
    release.protected(path)
    with path.open("r+b") as handle:
        original = handle.read()
        data = json.loads(original)
        if data["mcpServers"].get("checklist") != profile.MCP:
            encoded = (json.dumps(merge_mcp(data), indent=2) + "\n").encode()
            try:
                overwrite(handle, encoded)
            except OSError:
                overwrite(handle, original)
                raise
    actual = command(*DOCKER, "t3code", "jq", "-c", ".mcpServers.checklist", "/shared/mcp.json")
    if json.loads(actual) != profile.MCP:
        raise RuntimeError("stale MCP file mount, reload T3 during maintenance")
    if not registered():
        command(*DOCKER, "t3code", "fleet-agent", "sync-mcp", timeout=420)
        if not registered():
            raise RuntimeError("Checklist registration did not reach all provider settings")


def overwrite(handle, content):
    handle.seek(0)
    handle.write(content)
    handle.truncate()
    handle.flush()
    os.fsync(handle.fileno())


def registered():
    # Emit only a boolean. Never return a provider configuration to the host.
    script = """
    for file in "$HOME/.claude.json" "$HOME/.codex/config.toml" "$HOME/.gemini/config/mcp_config.json"
    do
        grep -Fq -- "$1" "$file" || { echo absent; exit 0; }
    done
    echo present
    """
    return command(*DOCKER, "t3code", "sh", "-c", script, "check", profile.CLIENT) == b"present"


def update(pin):
    release.protected(SETTINGS)
    settings = json.loads(SETTINGS.read_bytes())
    if command("bash", KIT / "ubuntu-update.sh", "use", timeout=45):
        print("Checklist update deferred while Pennyford is in use.")
        return
    enrolled(settings)
    profile.RELEASES.mkdir(exist_ok=True, mode=0o755)
    release.protected(profile.RELEASES, directory=True)
    profile.RELEASES.chmod(0o755)
    state = release.switch(profile.RELEASES, profile.FEED, settings, pin, Service(settings))
    register()
    release.retire_old(profile.RELEASES, release.active(profile.RELEASES))
    print(f"Checklist relay {state}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="action", required=True)
    setup = commands.add_parser("prepare")
    setup.add_argument("pin")
    setup.add_argument("--full-agent", action="store_true",
                       help="request all agent roles on each listed project for signed approval")
    setup.add_argument("--project", action="append", required=True, metavar="FOLDER=UUID")
    setup.add_argument("--provider", action="append", choices=profile.PROVIDERS)
    commands.add_parser("verify")
    commands.add_parser("update").add_argument("pin")
    args = parser.parse_args()
    if os.geteuid() != 0:
        raise ValueError("requires the Linux host administrator")
    os.umask(0o077)
    if args.action == "verify":
        if release.active(profile.RELEASES) is None:
            raise ValueError("no verified active release")
        return
    with Path("/run/checklist-relay.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        if args.action == "prepare":
            prepare(args)
        else:
            update(args.pin)


if __name__ == "__main__":
    main()
