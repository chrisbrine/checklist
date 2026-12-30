"""Isolated supervisors, page/ledger checks and a disposable store for the server install test."""
import argparse
import hashlib
import json
import os
import signal
import sqlite3
import subprocess
import sys
from contextlib import closing
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def prepare(root):
    parser = argparse.ArgumentParser()
    parser.add_argument("--prepare", action="store_true", required=True)
    parser.add_argument("--commit")
    parser.add_argument("--run-id")
    parser.add_argument("--state-dir", type=Path)
    args = parser.parse_args()
    folder = args.state_dir / "prepares" / args.run_id
    folder.mkdir(parents=True)
    # The two installed readers require the id and title of a ticket.
    answer = json.loads((root / "answer.json").read_bytes())
    refused = [] if all(isinstance(answer.get(k), str) for k in ("id", "title")) else ["ticket"]
    pages = dict(result="passed", answers=1, apps=dict(mac={}, web=dict(cannot_read=refused)))
    receipt = dict(commit=args.commit, run_id=args.run_id, kind="prepare", state="succeeded",
                   release_sha256=sha(root / "build/checklist-server"),
                   edge_sha256=sha(root / "build/checklist-transfer-edge"), page_check=pages)
    (folder / "status.json").write_text(json.dumps(receipt))


def protect(action, folder, forward, name, before, after):
    slot = Path(folder)
    plan = json.loads((slot / "migration-plan.json").read_bytes())
    assert (action, before, after) == ("protect", plan["before_sha"], plan["target_sha"])
    assert json.loads((slot / "qualification.json").read_bytes())["forward"] == forward
    with closing(sqlite3.connect(slot / "store")) as store:
        assert store.execute("PRAGMA integrity_check").fetchone() == ("ok",)
        assert store.execute("SELECT name FROM slots").fetchone() == (name,)


def migrate(server, action):
    config = Path(os.environ["CHECKLIST_SERVER_CONFIG"])
    assert action == "--migrate-only" and Path(server).is_file()
    with closing(sqlite3.connect(config.parent / "store")) as store:
        store.executescript(config.read_text())
        assert store.execute("SELECT version FROM ledger").fetchone() == (70269,)
    print("70269:abcd:true")


def serve(folder, role, port):
    if role.endswith("-edge"):
        signal.pause()
        return
    web = folder / "web-bundle"

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_GET(self):
            if role == "checklist-server":
                body = b"ready"
            else:
                body = (web / Path(self.path).name).read_bytes()
                if (folder / "slot/stale-web").exists():
                    body += b"stale"
            self.send_response(200)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    with HTTPServer(("127.0.0.1", int(port)), Handler) as server:
        server.serve_forever()


class Supervisor:
    """Own real child processes in lieu of modifying systemd on a shared host."""
    def __init__(self, root, ports):
        self.root = root
        self.ports = ports
        self.processes = {}
        self.open = True

    def control(self, action, *args):
        if args[-1] == "admission.service":
            if action == "show":
                return b"active" if self.open else b"inactive"
            if action == "is-active":
                assert self.open
            else:
                self.open = action == "start"
        elif action == "show":
            return str(self.processes[args[-1]].pid).encode()
        elif action == "is-active":
            assert self.processes[args[-1]].poll() is None
        elif action == "start":
            self.start(args)
        elif action == "stop":
            self.close()
        else:
            raise ValueError(action)

    def start(self, units):
        folder = (self.root / "current").resolve()
        for unit in units:
            role = unit.removesuffix(".service")
            command = [folder / role, "-IB", __file__, folder, role, str(self.ports.get(role, 0))]
            self.processes[unit] = subprocess.Popen(command, stdin=subprocess.DEVNULL)

    def close(self):
        for proc in self.processes.values():
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
        self.processes.clear()


if __name__ == "__main__":
    script = Path(__file__)
    if script.name == "deploy_runner.py":
        prepare(script.parent)
    elif script.name == "deploy_migrate.py":
        protect(*sys.argv[1:])
    elif sys.argv[-1] == "--migrate-only":
        migrate(*sys.argv[1:])
    else:
        serve(Path(sys.argv[1]), *sys.argv[2:])
