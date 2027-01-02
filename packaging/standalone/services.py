"""Private service roles in one isolated network namespace."""
import http.client
import json
import socket
import subprocess
import time

from database import as_role
from provision import API_PORT, BIN, BUCKETS, EDGE_PORT, ENV, ROOT, UID, run


def wait(check, seconds=30):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        try:
            if check():
                return
        except (OSError, http.client.HTTPException):
            pass
        time.sleep(.15)
    raise RuntimeError("service did not become ready")


def request(port, path, body=None, headers=None):
    client = http.client.HTTPConnection("127.0.0.1", port, timeout=3)
    try:
        client.request("GET" if body is None else "POST", path,
                       None if body is None else json.dumps(body), headers or {})
        response = client.getresponse()
        if response.status != 200:
            raise ConnectionError("dependency unavailable")
        return response.read()
    finally:
        client.close()


def admin(action, body=None):
    token = (ROOT / "operator/garage-admin").read_text()
    data = request(3903, "/v2/" + action, body, {
        "Authorization": "Bearer " + token, "Content-Type": "application/json"})
    return json.loads(data)


def provision_objects():
    cluster = admin("GetClusterStatus")
    if len(cluster["nodes"]) != 1 or cluster["layoutVersion"]:
        raise ValueError("expected an empty private object store")
    admin("UpdateClusterLayout", {"roles": [{"id": cluster["nodes"][0]["id"],
          "zone": "local", "tags": [], "capacity": 1024 ** 3}]})
    admin("ApplyClusterLayout", {"version": 1})
    buckets = [admin("CreateBucket", {"globalAlias": name})["id"] for name in BUCKETS]
    for role in ("api", "recovery"):
        access = (ROOT / role / "access").read_text()
        admin("ImportKey", {"accessKeyId": access, "name": role,
                            "secretAccessKey": (ROOT / role / "secret").read_text()})
        for bucket in buckets:
            admin("AllowBucketKey", {"bucketId": bucket, "accessKeyId": access,
                  "permissions": {"read": True, "write": True, "owner": False}})


def server_env(doc, role, address):
    root = ROOT / role
    config = dict(database_url_file=root / "database", server_id=doc["server_id"],
                  store_incarnation=doc["store_incarnation"], admission_key_file=root / "admission",
                  work_dir=root / "scratch", s3_access_key_file=root / "access",
                  s3_secret_key_file=root / "secret", s3_endpoint="http://127.0.0.1:3900",
                  browser_web_origin=doc["api"])
    if role == "recovery":
        config.update(profile="local_http", backup_pg_dump="/usr/lib/postgresql/19/bin/pg_dump",
                      backup_pg_service_file=root / "service", backup_root=root / "backups",
                      backup_age_identity_file=root / "age")
    else:
        config.update(profile="tls", authority=f"localhost:{API_PORT}", origin=doc["api"],
                      listen_addr=f"{address}:{API_PORT}", tls_key_file=root / "key",
                      tls_certificate_file=root / "cert", identity_key_file=root / "identity",
                      cursor_key_file=root / "cursor", transfer_origin=doc["edge"])
    return {"CHECKLIST_SERVER_" + k.upper(): str(v) for k, v in config.items()}


def edge_env(doc):
    root = ROOT / "edge"
    values = dict(server_id=doc["server_id"], incarnation=doc["store_incarnation"],
                  origin=doc["edge"], garage_addr="127.0.0.1:3900",
                  managed_bucket=BUCKETS[0], export_bucket=BUCKETS[1],
                  tls_cert_file=root / "cert", tls_key_file=root / "key",
                  caddy_socket=ROOT / "handoff/socket", caddy_uid=UID["guard"],
                  database_url_file=root / "database")
    return {"CHECKLIST_EDGE_" + k.upper(): str(v) for k, v in values.items()}


def stop(process):
    if process.poll() is None:
        process.terminate()
        try:
            process.wait(15)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()


class Stack:
    def __init__(self, doc, address):
        self.doc = doc
        self.address = address
        self.children = {}

    def spawn(self, role, args, env=None):
        self.children[role] = subprocess.Popen(
            args, env={**ENV, **(env or {})}, **as_role(role), stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

    def check(self):
        for role, child in self.children.items():
            if child.poll() is not None:
                raise RuntimeError(f"{role} exited with {child.returncode}")
        return True

    def dependencies(self, new):
        data = ROOT / "postgres/data"
        if new:
            run(["initdb", "-D", data, "--auth-local=peer", "--auth-host=scram-sha-256",
                 "--encoding=UTF8", "--locale=C"], **as_role("postgres"))
        self.spawn("postgres", ["postgres", "-D", data, "-k", ROOT / "postgres",
                                "-h", "127.0.0.1", "-c", "log_statement=none",
                                "-c", "max_connections=180"])
        self.spawn("garage", ["/objects/garage", "-c", ROOT / "garage/config.toml", "server"],
                   {"RUST_LOG": "off"})
        wait(lambda: self.check() and admin("GetClusterStatus"))
        wait(lambda: self.check() and reachable(5432))

    def initialize(self):
        config = server_env(self.doc, "api", "127.0.0.1")
        config.update(CHECKLIST_SERVER_MIGRATE_ON_START="true",
                      CHECKLIST_SERVER_DATABASE_URL_FILE="/state/migration/database")
        self.spawn("api", [BIN / "checklist-server"], config)
        wait(lambda: self.check() and request(8081, "/readyz"), 90)
        stop(self.children.pop("api"))

    def start(self):
        self.spawn("api", [BIN / "checklist-server"], server_env(self.doc, "api", self.address))
        wait(lambda: self.check() and request(8081, "/readyz"))
        self.spawn("edge", [BIN / "checklist-transfer-edge"], edge_env(self.doc))
        wait(lambda: self.check() and (ROOT / "handoff/socket").is_socket())
        self.spawn("guard", [BIN / "checklist-guard", f"{self.address}:{EDGE_PORT}",
                             ROOT / "handoff/socket"])

    def start_recovery(self):
        self.spawn("recovery", [BIN / "checklist-server", "--private-backup-worker"],
                   server_env(self.doc, "recovery", self.address))

    def close(self):
        for child in reversed(self.children.values()):
            stop(child)


def reachable(port):
    with socket.create_connection(("127.0.0.1", port), 1):
        return True
