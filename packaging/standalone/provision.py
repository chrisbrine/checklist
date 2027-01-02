"""Create the private installation and its signed public connection profile."""
import hashlib
import json
import os
import secrets
import subprocess
import uuid
from pathlib import Path

ROOT = Path("/state")
BIN = Path("/bundle")
UID = dict(postgres=999, garage=4011, api=4012, edge=4013, guard=4014,
           recovery=4015, migration=4016, operator=0)
BUCKETS = ("checklist-managed", "checklist-exports")
API_PORT, EDGE_PORT = 18443, 18444
ENV = {"PATH": "/usr/lib/postgresql/19/bin:/usr/bin:/bin", "LANG": "C.UTF-8"}


def run(args, data=None, **kwargs):
    result = subprocess.run(args, input=data, env=ENV, capture_output=True,
                            timeout=60, **kwargs)
    if result.returncode:
        raise RuntimeError(f"{Path(args[0]).name} failed with {result.returncode}")
    return result.stdout


def save(file, data, uid=0):
    with file.open("xb") as stream:
        stream.write(data if isinstance(data, bytes) else data.encode())
        os.fchmod(stream.fileno(), 0o600)
        os.fchown(stream.fileno(), uid, uid)
        stream.flush()
        os.fsync(stream.fileno())


def folder(path, uid=0, mode=0o700, group=None):
    path.mkdir(mode=0o700)
    # A default ACL can make the socket group read-only even after chmod
    # 0660, or give named users access. Only normalize this new directory.
    for attr in os.listxattr(path):
        if attr in ("system.posix_acl_access", "system.posix_acl_default"):
            os.removexattr(path, attr)
    os.chown(path, uid, group if group is not None else uid)
    path.chmod(mode)


def digest(file):
    with file.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def issue(role):
    ca = ROOT / "operator"
    path = ROOT / role
    req = run(["openssl", "req", "-new", "-newkey", "ec",
               "-pkeyopt", "ec_paramgen_curve:P-256", "-nodes", "-subj", "/CN=localhost",
               "-keyout", path / "key", "-addext", "subjectAltName=DNS:localhost",
               "-addext", "extendedKeyUsage=serverAuth"])
    os.chown(path / "key", UID[role], UID[role])
    pem = run(["openssl", "x509", "-req", "-CA", ca / "ca.pem",
               "-CAkey", ca / "ca.key", "-set_serial", str(secrets.randbits(128) + 1),
               "-copy_extensions", "copy", "-days", "90"], req)
    save(path / "cert", pem, UID[role])
    return hashlib.sha256(run(["openssl", "x509", "-outform", "DER"], pem)).hexdigest()


def profile():
    ca = ROOT / "operator"
    run(["openssl", "req", "-x509", "-newkey", "ec", "-nodes",
         "-pkeyopt", "ec_paramgen_curve:P-256", "-subj", "/CN=Checklist private installation",
         "-addext", "basicConstraints=critical,CA:TRUE,pathlen:0",
         "-addext", "keyUsage=critical,keyCertSign,cRLSign",
         "-days", "3650", "-keyout", ca / "ca.key", "-out", ca / "ca.pem"])
    run(["openssl", "genpkey", "-algorithm", "ED25519", "-out", ca / "signing"])
    save(ca / "public", run(["openssl", "pkey", "-in", ca / "signing", "-pubout"]))
    doc = {"schema": "checklist-local/1", "server_id": str(uuid.uuid4()),
           "store_incarnation": str(uuid.uuid4()), "ca": (ca / "ca.pem").read_text(),
           "api": f"https://localhost:{API_PORT}", "edge": f"https://localhost:{EDGE_PORT}",
           "api_pin": issue("api"), "edge_pin": issue("edge"),
           "artifacts": {name: digest(BIN / name) for name in
                         ("checklist-server", "checklist-guard", "checklist-transfer-edge",
                          "grants.sql", "age-keygen", "manifest")}}
    save(ca / "profile", json.dumps(doc, sort_keys=True))
    save(ca / "signature", run(["openssl", "pkeyutl", "-sign", "-rawin",
                                "-inkey", ca / "signing", "-in", ca / "profile"]))
    return doc


def verify(path, expected):
    if digest(path / "public") != expected:
        raise ValueError("installation signing key mismatch")
    run(["openssl", "pkeyutl", "-verify", "-rawin", "-pubin", "-inkey", path / "public",
         "-in", path / "profile", "-sigfile", path / "signature"])
    doc = json.loads((path / "profile").read_bytes())
    if (doc["schema"], doc["api"], doc["edge"]) != (
            "checklist-local/1", f"https://localhost:{API_PORT}", f"https://localhost:{EDGE_PORT}"):
        raise ValueError("unknown installation or origin")
    for key in ("server_id", "store_incarnation"):
        if uuid.UUID(doc[key]).version != 4:
            raise ValueError("invalid installation identity")
    return doc


def credentials():
    for name in ("identity", "admission", "cursor"):
        key = secrets.token_urlsafe(32)
        save(ROOT / "api" / name, key, UID["api"])
        if name == "admission":
            save(ROOT / "recovery" / name, key, UID["recovery"])
    for role in ("api", "recovery"):
        save(ROOT / role / "access", "GK" + secrets.token_hex(12), UID[role])
        save(ROOT / role / "secret", secrets.token_hex(32), UID[role])
    save(ROOT / "recovery/age", run([BIN / "age-keygen"]), UID["recovery"])
    admin = secrets.token_hex(32)
    save(ROOT / "operator/garage-admin", admin)
    save(ROOT / "garage/config.toml", f'''metadata_dir = "/state/garage/meta"
data_dir = "/state/garage/data"
db_engine = "sqlite"
replication_factor = 1
rpc_bind_addr = "127.0.0.1:3901"
rpc_public_addr = "127.0.0.1:3901"
rpc_secret = "{secrets.token_hex(32)}"
[s3_api]
s3_region = "us-east-1"
api_bind_addr = "127.0.0.1:3900"
[admin]
api_bind_addr = "127.0.0.1:3903"
admin_token = "{admin}"
''', UID["garage"])


def create():
    if any(ROOT.iterdir()):
        raise ValueError("new installation requires empty storage")
    ROOT.chmod(0o711)
    for role, uid in UID.items():
        folder(ROOT / role, uid)
    folder(ROOT / "handoff", UID["edge"], 0o2750, UID["guard"])
    for role in ("api", "recovery"):
        folder(ROOT / role / "scratch", UID[role])
    folder(ROOT / "recovery/backups", UID["recovery"])
    credentials()
    return profile()
