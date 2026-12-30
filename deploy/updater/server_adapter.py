"""Fleet checks and systemd activation for a channel-managed server installation."""
import hashlib
import http.client
import json
import os
import re
import shutil
import sys
import time
from pathlib import Path
from urllib.parse import urlsplit

from channel_client import REPO, require
from bundles import web_files
from stage_release import SERVER, digest
from storage import regular


def fetch(url, probe=None):
    for attempt in range(20):
        try:
            return request(url, probe)
        except (OSError, http.client.HTTPException):
            if attempt == 19:
                raise
            time.sleep(0.25)


def request(url, probe):
    address = urlsplit(url)
    require(not address.username and not address.password and address.hostname, "invalid health URL")
    if address.scheme == "https":
        connection = http.client.HTTPSConnection(address.hostname, address.port, timeout=3)
    else:
        require(address.scheme == "http" and address.hostname in ("127.0.0.1", "::1"),
                "cleartext probes require loopback")
        connection = http.client.HTTPConnection(address.hostname, address.port, timeout=3)
    try:
        path = (address.path or "/") + ("?" + address.query if address.query else "")
        headers = {"Cache-Control": "no-store"}
        if probe:
            connection.connect()
            headers.update(probe(connection.sock))
        connection.request("GET", path, headers=headers)
        response = connection.getresponse()
        if response.status in (502, 503, 504):
            raise ConnectionError("service starting")
        require(response.status == 200, "health probe failed")
        return response.read(32 * 1024 * 1024 + 1)
    finally:
        connection.close()


def probe_headers(pid, sock):
    # Confirm the peer of this exact loopback connection belongs to the
    # staged MainPID before sending a private probe or accepting its answer.
    proc = Path("/proc") / str(pid)
    remote, local = sock.getpeername(), sock.getsockname()
    require(remote[0] == local[0] == "127.0.0.1", "private probe must use IPv4 loopback")
    endpoints = [f"0100007F:{port:04X}" for port in (remote[1], local[1])]
    for _ in range(30):
        rows = (proc / "net/tcp").read_text().splitlines()[1:]
        sockets = {f"socket:[{row[9]}]" for row in map(str.split, rows)
                   if row[1:3] == endpoints and row[3] == "01" and row[9] != "0"}
        if sockets and any(os.readlink(fd) in sockets for fd in (proc / "fd").iterdir()):
            break
        time.sleep(0.01)
    else:
        raise ValueError("answer connection does not belong to candidate")
    directory = os.environ.get("CREDENTIALS_DIRECTORY")
    if not directory:
        return {}
    token = (Path(directory) / "page-probe").read_text().strip()
    require(re.fullmatch(r"[!-~]{1,256}", token), "invalid private probe credential")
    return {"Authorization": "Bearer " + token}


def web_identity(web):
    # The manifest digest names the whole package only after verifying every member.
    return digest(web_files(web)["manifest.json"]).hex()


def verify_pair(candidate, run):
    edge = digest(candidate / "checklist-transfer-edge").hex()
    reported = run([candidate / "checklist-server", "--transfer-edge-sha256"])
    require(reported == edge.encode("ascii"), "transfer edge digest mismatch")


def validate_pages(pages, identities):
    count = pages.get("answers")
    require(type(count) is int and count > 0 and not pages.get("exception")
            and pages.get("result", "passed") == "passed", "incomplete answer check")
    for app in ("web", "candidate", "mac"):
        status = pages["apps"].get(app, {})
        require(not any(status.get(key) for key in
                        ("cannot_read", "not_checked", "error", "refused", "unjudged")),
                "incompatible page answers")
        reads = status.get("read")
        require(type(reads) is int and reads > 0, "missing reader evidence")
        if app != "mac":
            require(status.get("release") == identities[app] and reads == count,
                    "web identity or coverage mismatch")


def record_answers(slot, folder, base, pid):
    require(re.fullmatch(r"http://127\.0\.0\.1:[0-9]{1,5}", base), "expected private probe URL")
    folder.mkdir(parents=True)
    probes = json.loads((slot / "page-probes.json").read_bytes())
    require(probes and isinstance(probes, list), "empty page probe plan")
    for probe in probes:
        suite, address = probe["suite"], probe["address"]
        require(re.fullmatch("[a-z0-9_]+", suite) and not address.startswith("/")
                and "#" not in address and ".." not in address, "invalid page probe")
        answer = json.loads(fetch(base + "/v1/" + address, lambda sock: probe_headers(pid, sock)))
        row = dict(address=address, decoder=probe["decoder"], scope=probe["scope"], answer=answer)
        with (folder / (suite + ".jsonl")).open("a") as output:
            print(json.dumps(row), file=output)
    return len(probes)


def read_pages(folder, readers, state, deploy):
    # Fleet's normal summary truncates identities and can omit the web reader.
    # Use its closed runner with the actual packages and retain per-reader counts.
    sys.path.insert(0, str(deploy))
    try:
        import mac_app
        import page_check
    finally:
        sys.path.pop(0)
    known, doubt = mac_app.in_use(state)
    require(known and not doubt, "missing or stale Mac identity")
    mac = state / mac_app.KEPT / known["fingerprint"]
    require((mac / "app").is_dir(), "missing installed Mac field lists")
    shutil.copytree(mac, folder / "apps/mac")
    shutil.copytree(REPO / "apps/web/testing/answers", folder / "program")
    shutil.copy(REPO / "apps/macos/Tests/Shared/page-names.json", folder)
    (folder / "package.json").write_text('{"type":"module"}')
    for name, web in readers.items():
        copy = folder / "apps" / name / "page"
        shutil.copytree(web, copy, symlinks=True)
        require(web_identity(copy) == web_identity(web), "web reader copy mismatch")
    mac_app.readable(folder)
    output = page_check.closed(folder, "node", "/in/program/read.js", "/in")
    pages = json.loads(output.splitlines()[-1])
    for name in readers:
        actual = web_identity(folder / "apps" / name / "page")
        require(name in pages["apps"] and pages["apps"][name].get("release", actual) == actual,
                "unexpected reader identity")
        pages["apps"][name]["release"] = actual
    return pages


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
        self.probe = self.settings["probe_unit"]
        require(re.fullmatch(r"[A-Za-z0-9_.-]+@\.service", self.probe), "invalid probe template")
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
            if tx["phase"] == "qualify":
                self.control("stop", self.probe_unit(Path(tx["candidate"])))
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
        verify_pair(candidate, self.run)
        tx["web"] = self.identities(tx)
        slot = Path(self.settings["slots"]) / tx["commit"]
        require(slot.resolve(strict=True) == slot and slot.is_dir(), "invalid prepared slot")
        prior = (Path(tx["previous"]) / "slot").resolve(strict=True)
        require(not slot.samefile(prior), "refusing to migrate the active slot")
        (candidate / "slot").symlink_to(slot, target_is_directory=True)

    def probe_unit(self, candidate):
        return self.probe.replace("@", "@" + candidate.name)

    def readers(self, tx):
        current = (self.root / "current").resolve(strict=True)
        require(current == Path(tx["previous"]), "installed reader changed")
        return {"web": current / "web-bundle", "candidate": Path(tx["candidate"]) / "web-bundle"}

    def identities(self, tx):
        return {name: web_identity(web) for name, web in self.readers(tx).items()}

    def answers(self, tx):
        candidate = Path(tx["candidate"])
        unit = self.probe_unit(candidate)
        server = candidate / "checklist-server"
        folder = Path(tx["work"]) / "pages"
        try:
            self.control("start", unit)
            pid = self.running(unit, server)
            expected = record_answers(candidate / "slot", folder / "answers", self.settings["probe_url"], pid)
            require(self.running(unit, server) == pid, "probe server restarted")
        finally:
            self.control("stop", unit)
        pages = read_pages(folder, self.readers(tx), self.state, self.deploy)
        require(pages.get("answers") == expected, "incomplete page probe results")
        validate_pages(pages, tx["web"])
        require(self.identities(tx) == tx["web"], "web package changed during qualification")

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

    def running(self, unit, binary):
        self.control("is-active", "--quiet", unit)
        pid = int(self.control("show", "--property=MainPID", "--value", unit))
        require(pid > 0 and (Path("/proc") / str(pid) / "exe").samefile(binary),
                "running executable differs from selected release")
        return pid

    def health(self, active):
        require((self.root / "current").resolve(strict=True) == active, "wrong release pointer")
        for binary, unit in self.units.items():
            self.running(unit, active / binary)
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
