"""Isolated supervisors, page/ledger checks and a disposable store for the server install test."""
import hashlib
import json
import os
import shutil
import signal
import sqlite3
import subprocess
import sys
from contextlib import closing
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


# A stand-alone ELF with an embedded transfer pin. Its HTTP response is
# supplied by the isolated supervisor, never by a release rebuild.
SERVER_SOURCE = r"""
#include <arpa/inet.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

int main(int argc, char **argv) {
    if (argc == 2 && !strcmp(argv[1], "--transfer-edge-sha256")) {
        puts(EDGE);
        return 0;
    }
    if (argc != 3) return 1;
    int fd = socket(AF_INET, SOCK_STREAM, 0), on = 1;
    struct sockaddr_in addr = {.sin_family = AF_INET, .sin_port = htons(atoi(argv[1])),
                               .sin_addr.s_addr = htonl(INADDR_LOOPBACK)};
    setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &on, sizeof(on));
    if (bind(fd, (void *)&addr, sizeof(addr)) || listen(fd, 4)) return 2;
    for (;;) {
        int client = accept(fd, NULL, NULL);
        char buf[1024];
        if (client < 0) return 3;
        if (read(client, buf, sizeof(buf)) > 0)
            dprintf(client, "HTTP/1.0 200 OK\r\nContent-Length: %zu\r\n\r\n%s", strlen(argv[2]), argv[2]);
        close(client);
    }
}
"""


def build_server(folder):
    edge = sha(folder / "checklist-transfer-edge")
    subprocess.run(["cc", "-x", "c", f'-DEDGE="{edge}"', "-", "-o", folder / "checklist-server"],
                   input=SERVER_SOURCE, text=True, check=True)


def closed(folder, node, program, root):
    assert (node, program, root) == ("node", "/in/program/read.js", "/in")
    return subprocess.check_output([node, folder / "program/read.js", folder], text=True)


def install_readers(root, web, slot):
    app = root / "mac-apps/installed"
    shutil.copytree(web, app / "page")
    lists = app / "app/lists"
    lists.mkdir(parents=True)
    read = dict(path="tickets", example="tickets", query=[], suite="browser_tickets")
    pages = dict(ticket=dict(fields=["id", "title"], reads=[read]))
    (lists / "ticket.json").write_text(json.dumps(dict(pages=pages)))
    probe = dict(address="tickets", decoder="ticket", scope={}, suite=read["suite"])
    (slot / "page-probes.json").write_text(json.dumps([probe]))
    (slot / "answer.json").write_text('{"id":"one","title":"A ticket"}')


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
        self.actions = []

    def control(self, action, *args):
        self.actions.append((action, args))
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
            self.close(args)
        else:
            raise ValueError(action)

    def start(self, units):
        folder = (self.root / "current").resolve()
        for unit in units:
            role = unit.removesuffix(".service")
            command = [folder / role, "-IB", __file__, folder, role, str(self.ports.get(role, 0))]
            if role.startswith("probe@"):
                candidate = self.root / role.split("@")[1]
                data = json.loads((candidate / "slot/answer.json").read_bytes())
                command = [candidate / "checklist-server", str(self.ports["probe"]), json.dumps(dict(data=data))]
            elif role == "checklist-server" and folder.name != "release-old":
                command = [folder / role, str(self.ports[role]), "ready"]
            self.processes[unit] = subprocess.Popen(command, stdin=subprocess.DEVNULL)

    def close(self, units=None):
        for unit in set(units or self.processes) & self.processes.keys():
            proc = self.processes.pop(unit)
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()


if __name__ == "__main__":
    script = Path(__file__)
    if script.name == "deploy_migrate.py":
        protect(*sys.argv[1:])
    elif sys.argv[-1] == "--migrate-only":
        migrate(*sys.argv[1:])
    else:
        serve(Path(sys.argv[1]), *sys.argv[2:])
