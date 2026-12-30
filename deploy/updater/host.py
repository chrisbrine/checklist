"""Host admission, qualification, service control and post-switch probes."""
import json
import os
import re
import subprocess
import sys
from pathlib import Path

from channel_client import REPO, manifest, require
from stage_release import digest, programs
from storage import Busy
from server_adapter import ServerAdapter
import sockets_ready


def run(args, *, timeout=90, env=None, busy=False, raw=False):
    env = dict(os.environ if env is None else env)
    for key in ("GITEA_TOKEN", "GITHUB_RELEASE_TOKEN", "GITHUB_TOKEN", "CHECKLIST_RELEASE_SIGNING_KEY_B64"):
        env.pop(key, None)
    result = subprocess.run(args, check=False, capture_output=True, stdin=subprocess.DEVNULL,
                            timeout=timeout, env=env)
    if busy and result.returncode == 75:
        raise Busy("host in use")
    result.check_returncode()
    return result.stdout if raw else result.stdout.strip()


def connections(paths):
    if sys.platform == "linux":
        for line in Path("/proc/net/unix").read_text().splitlines()[1:]:
            fields = line.split(maxsplit=7)
            if len(fields) == 8 and fields[7] in paths and fields[5] != "01":
                return True
        return False
    result = run(["/usr/sbin/lsof", "-nP", "-U", "-Fn"]).decode()
    return any(line.startswith("n" + path) and "->" in line
               for path in paths for line in result.splitlines())


def busy_clients(config):
    if any(Path(path).exists() for path in config.get("busy_files", [])):
        return True
    if config["target"] == manifest.WINDOWS:
        running = run(["tasklist.exe", "/FO", "CSV", "/NH"]).lower()
        return any(b'"' + name.encode() + b'"' in running for name in programs(manifest.WINDOWS))
    return connections(config["sockets"])


class Host:
    def __init__(self, config):
        self.config = config
        self.target = config["target"]
        self.server = self.target == manifest.LINUX
        self.pennyford = config.get("pennyford", False)
        self.adapter = ServerAdapter(config, run) if self.server and "server" in config else None
        require(not self.adapter or "hook" not in config, "choose one server adapter")
        if not self.adapter:
            require(Path(config["hook"][0]).is_absolute(), "absolute gate command required")
        if self.pennyford:
            sys.path.insert(0, str(REPO / "deploy/clients/pennyford"))
            import relay
            require(set(config["sockets"]) == {str(p) for p in relay.sockets()}, "wrong broker sockets")
        if self.target in (manifest.STATIC, manifest.DARWIN):
            require(config["sockets"] and all(Path(p).is_absolute() for p in config["sockets"]),
                    "expected broker socket paths")

    def gate(self, action, tx):
        if self.adapter:
            return self.adapter.gate(action, tx)
        args = [*self.config["hook"], action, tx["candidate"], tx["previous"], tx["manifest"]]
        return run(args, timeout=3600, busy=action == "fence")

    def prepare(self, tx):
        candidate = Path(tx["candidate"])
        if self.server and not self.adapter:
            script = REPO / "deploy/nalgrove/check-preparation.py"
            env = dict(os.environ, TMPDIR=tx["work"])
            run([sys.executable, "-B", script, "--require-web", self.config["stack"]], env=env)
        elif self.target == manifest.DARWIN:
            sys.path.insert(0, str(REPO / "deploy/clients/macos"))
            from mac_host_security import verify_codesign
            verify_codesign(candidate / "checklist", "org.checklist.app.cli", True)
        elif self.pennyford:
            prepare_pennyford(tx)
        self.gate("preflight", tx)

    def idle(self):
        if self.pennyford:
            import relay
            if relay.command("bash", relay.KIT / "ubuntu-update.sh", "use", timeout=45):
                raise Busy("Fleet in use")
        if not self.server and busy_clients(self.config):
            raise Busy("active client")

    def qualify(self, tx):
        if self.server:
            self.gate("backup", tx)
            self.gate("migrate", tx)
            self.gate("answers", tx)
        minimum = json.loads(Path(tx["manifest"]).read_bytes())["min_server_schema_migration"]
        schema = self.gate("schema", tx).decode("ascii")
        require(re.fullmatch("[0-9]{6}", schema) and schema >= minimum, "incompatible schema")

    def control(self, action, tx):
        if action == "stop" and self.target in (manifest.STATIC, manifest.DARWIN):
            self.before = sockets_ready.generation(self.config["sockets"])
        if self.server:
            self.gate(action, tx)
        elif self.target == manifest.STATIC:
            run(["systemctl", action, "checklist-container-host.service"])
        elif self.target == manifest.DARWIN:
            label = "com.checklist.mac-supervisor"
            if action == "stop":
                if subprocess.run(["/bin/launchctl", "print", "system/" + label],
                                  capture_output=True, timeout=15).returncode == 0:
                    run(["/bin/launchctl", "bootout", "system/" + label])
            else:
                run(["/bin/launchctl", "bootstrap", "system", f"/Library/LaunchDaemons/{label}.plist"])

    def health(self, active, tx, rollback=False):
        if not self.server:
            cli, relay = programs(self.target)
            run([active / cli, "--version"])
            if not rollback or (active / relay).exists():
                run([active / relay, "--help"])
            if self.target in (manifest.STATIC, manifest.DARWIN):
                sockets_ready.wait_ready(self.config["sockets"], self.before)
            if self.target == manifest.STATIC:
                run(["systemctl", "is-active", "--quiet", "checklist-container-host.service"])
            if self.target == manifest.DARWIN:
                run(["/bin/launchctl", "print", "system/com.checklist.mac-supervisor"])
            if self.pennyford:
                import relay as broker
                broker.Service(json.loads(broker.SETTINGS.read_bytes())).ready()
        self.gate("restored" if rollback else "health", tx)


def prepare_pennyford(tx):
    import relay
    import release
    release.protected(relay.SETTINGS)
    profile = json.loads(relay.SETTINGS.read_bytes())
    relay.enrolled(profile)
    registry = relay.Registry(relay.KIT / "mcp.json", relay.docker, profile["providers"])
    registry.check_mount()
    require(registry.inspect() and registry.matches(relay.profile.MCP), "repair provider registration first")
    require(not (relay.profile.RELEASES / "pending").exists(), "unfinished manual installation")
    previous = release.active(relay.profile.RELEASES)
    require(previous == Path(tx["previous"]), "wrong broker installation")
    candidate = Path(tx["candidate"])
    # The signed digest authenticates the compressed archive. The broker pins
    # the executable inode it admits, before the host preflight can touch it.
    release.configure(candidate, profile, digest(candidate / "checklist").hex(), previous)
