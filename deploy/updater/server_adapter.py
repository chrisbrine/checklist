"""Fleet checks and systemd activation for a channel-managed server installation."""
import hashlib
import http.client
import json
import os
import re
import sys
import time
import uuid
from pathlib import Path
from urllib.parse import urlsplit

from channel_client import require
from stage_release import SERVER, digest
from storage import regular


def fetch(url):
    for attempt in range(20):
        try:
            return request(url)
        except (OSError, http.client.HTTPException):
            if attempt == 19:
                raise
            time.sleep(0.25)


def request(url):
    address = urlsplit(url)
    require(not address.username and not address.password and address.hostname, "invalid health URL")
    if address.scheme == "https":
        connection = http.client.HTTPSConnection(address.hostname, address.port, timeout=3)
    else:
        require(address.scheme == "http" and address.hostname in ("127.0.0.1", "::1"),
                "cleartext probes require loopback")
        connection = http.client.HTTPConnection(address.hostname, address.port, timeout=3)
    try:
        connection.request("GET", address.path or "/", headers={"Cache-Control": "no-store"})
        response = connection.getresponse()
        if response.status in (502, 503, 504):
            raise ConnectionError("service starting")
        require(response.status == 200, "health probe failed")
        return response.read(32 * 1024 * 1024 + 1)
    finally:
        connection.close()


def validate_pages(receipt, commit, candidate):
    require(receipt["kind"] == "prepare" and receipt["state"] == "succeeded"
            and receipt["commit"] == commit, "wrong or failed Fleet preparation")
    for field, name in (("release_sha256", "checklist-server"), ("edge_sha256", "checklist-transfer-edge")):
        require(receipt[field] == digest(candidate / name).hex(), "prepared binaries differ")
    pages = receipt["page_check"]
    require(pages["result"] == "passed" and pages["answers"] > 0 and not pages.get("exception"),
            "incomplete answer check")
    for app in ("web", "mac"):
        status = pages["apps"][app]
        require(not any(status.get(key) for key in ("cannot_read", "not_checked", "error", "refused")),
                "incompatible page answers")


class ServerAdapter:
    def __init__(self, config, run):
        self.settings = config["server"]
        self.run = run
        self.root = Path(config["root"])
        self.stack = Path(config.get("stack", "/opt/fleet/stacks/checklist"))
        self.deploy = Path(self.settings.get("deploy", "/opt/checklist/deploy"))
        self.state = Path(self.settings.get("state", "/var/lib/checklist-deploy"))
        self.units = self.settings["units"]
        self.ingress = self.settings["ingress"]
        names = {*self.units.values(), self.ingress}
        require(self.units.keys() == set(SERVER) and len(names) == len(SERVER) + 1
                and all(re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9_.@-]*\.service", name) for name in names),
                "expected four distinct service units and a dedicated admission unit")

    def control(self, *args):
        return self.run([*self.settings.get("systemctl", ["/usr/bin/systemctl"]), *args])

    def gate(self, action, tx):
        if action == "schema":
            return tx["schema"].encode()
        if action in ("stop", "start"):
            return self.control(action, *self.units.values())
        if action in ("health", "restored"):
            return self.health(Path(tx["candidate" if action == "health" else "previous"]))
        if action == "fence":
            self.control("stop", self.ingress)
            state = self.control("show", "--property=ActiveState", "--value", self.ingress)
            require(state == b"inactive", "admission still open")
        elif action == "resume":
            self.control("start", self.ingress)
            self.control("is-active", "--quiet", self.ingress)
        elif action == "rollback":
            # The old slot, including its data, was never migrated in place.
            require((self.root / "current").resolve(strict=True) == Path(tx["previous"]),
                    "previous release not restored")
        else:
            return {"preflight": self.prepare, "backup": self.backup, "migrate": self.migrate,
                    "answers": self.answers}[action](tx)

    def prepare(self, tx):
        candidate = Path(tx["candidate"])
        tx["commit"] = json.loads(Path(tx["manifest"]).read_bytes())["commit_sha"]
        tx["forward"] = digest(candidate / "checklist-server").hex()
        tx["run"] = str(uuid.uuid4())
        slot = Path(self.settings["slots"]) / tx["commit"]
        require(slot.resolve(strict=True) == slot and slot.is_dir(), "invalid prepared slot")
        prior = (Path(tx["previous"]) / "slot").resolve(strict=True)
        require(not slot.samefile(prior), "refusing to migrate the active slot")
        (candidate / "slot").symlink_to(slot, target_is_directory=True)
        self.run([sys.executable, "-IB", self.deploy / "deploy_runner.py", "--prepare",
                  "--commit", tx["commit"], "--run-id", tx["run"], "--state-dir", self.state],
                 timeout=7200)
        self.answers(tx)

    def answers(self, tx):
        path = self.state / "prepares" / tx["run"] / "status.json"
        regular(path)
        receipt = json.loads(path.read_bytes())
        require(receipt["run_id"] == tx["run"], "wrong preparation run")
        validate_pages(receipt, tx["commit"], Path(tx["candidate"]))

    def backup(self, tx):
        self.run(["/bin/bash", self.stack / "manage.sh", "check-backup"], timeout=3600)
        slot = Path(tx["candidate"]) / "slot"
        plan = json.loads((slot / "migration-plan.json").read_bytes())
        proof = json.loads((slot / "qualification.json").read_bytes())
        require(proof["forward"] == tx["forward"] and proof["commit"] == tx["commit"]
                and proof["prior"] == digest(Path(tx["previous"]) / "checklist-server").hex(),
                "backup belongs to another release")
        backup = Path(proof["backup"])
        require(backup.is_absolute(), "backup path must be absolute")
        regular(backup)
        require(backup.stat().st_size and digest(backup).hex() == proof["backup_sha256"],
                "backup readback mismatch")
        before, after = plan["before_sha"], plan["target_sha"]
        if plan["upcoming_rows"]:
            self.run([sys.executable, "-IB", self.deploy / "deploy_migrate.py", "protect",
                      slot.resolve(), tx["forward"], proof["slot"], before, after], timeout=3600)
        else:
            require(before == after, "missing migration plan")
        tx["ledger"] = after

    def migrate(self, tx):
        candidate = Path(tx["candidate"])
        settings = candidate / "slot/server.toml"
        regular(settings)
        env = dict(os.environ, CHECKLIST_SERVER_CONFIG=str(settings))
        command = [*self.settings.get("migration_prefix", []), candidate / "checklist-server", "--migrate-only"]
        ledger = self.run(command, timeout=3600, env=env, raw=True)
        require(hashlib.sha256(ledger).hexdigest() == tx["ledger"], "migration ledger mismatch")
        rows = ledger.decode("ascii").splitlines()
        require(rows and all(re.fullmatch(r"[0-9]{1,6}:[0-9a-f]+:true", row) for row in rows),
                "migration did not succeed")
        tx["schema"] = rows[-1].split(":")[0].zfill(6)

    def health(self, active):
        require((self.root / "current").resolve(strict=True) == active, "wrong release pointer")
        for binary, unit in self.units.items():
            self.control("is-active", "--quiet", unit)
            pid = int(self.control("show", "--property=MainPID", "--value", unit))
            require(pid > 0 and (Path("/proc") / str(pid) / "exe").samefile(active / binary),
                    "running executable differs from selected release")
        fetch(self.settings["ready_url"])
        web = active / "web-bundle"
        inventory = json.loads((web / "asset-manifest.json").read_bytes())
        require(any(row["path"] == "index.html" for row in inventory["files"]), "missing web entry")
        for row in inventory["files"]:
            name = row["path"]
            require(re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]*", name), "unsafe web asset path")
            body = fetch(self.settings["web_url"].rstrip("/") + "/" + name)
            require(len(body) == row["bytes"] and hashlib.sha256(body).hexdigest() == row["sha256"],
                    "served web bundle differs from selected release")
