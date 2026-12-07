"""Drive the real offline move against the S5 disposable services."""

from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, HTTPServer
import os
from pathlib import Path
import shutil
import ssl
import subprocess
import sys
from threading import Thread

HERE = Path(__file__).resolve().parent
DRIVER = HERE.parents[1] / "src/move_verify/cli.py"
sys.path.insert(0, str(DRIVER.parent))

from evidence import canonical, decode, require, sha, write_json
from fixture_garage import admin, allow_bucket, data_plane, find_bucket, remove_bucket
from garage import Garage, probe_key
from postgres import identifier, literal, postgres
from schema_audit import acl_digest
from verify import sign_p256


OWNER = "w2-cutover-owner"


def provision(root, attempt):
    destination = decode((root / "destination.json").read_bytes())
    require(destination["build"] == os.environ["MOVE_VERIFY_IMPORTER_BUILD"], "wrong S5 importer build")
    created = admin("CreateBucket", body={"globalAlias": attempt.name})
    bucket_id = created["id"]
    access = allow_bucket(bucket_id)
    admin("AddBucketAlias", body={"bucketId": bucket_id, "globalAlias": destination["bucket"]})
    nonce = os.environ["MOVE_VERIFY_GARAGE_PROBE"]
    key = probe_key(nonce)
    garage = Garage(destination, 10)
    garage.client.put_object(Bucket=garage.bucket, Key=key, Body=nonce.encode())
    return {"attempt": attempt.name, "service_stopped": True, "created_bucket_id": bucket_id,
            "mover_access_key_id": access, "destination": destination,
            "garage_bucket": admin("GetBucketInfo", id=bucket_id),
            "garage_probe": admin("InspectObject", bucketId=bucket_id, key=key)}


def discard(root, attempt):
    database = os.environ["PGDATABASE"]
    require(database.startswith("identity_") and len(database) == 41
            and all(char in "0123456789abcdef" for char in database[9:]), "wrong disposable database")
    destination = decode((root / "destination.json").read_bytes())
    if psql("checklist_2b", f"SELECT 1 FROM pg_database WHERE datname={literal(database)}"):
        check = ("SELECT 1 FROM checklist.installation WHERE "
                 f"server_id={literal(destination['server'])} AND incarnation={literal(destination['incarnation'])} "
                 "AND NOT EXISTS (SELECT FROM checklist.promotion_boundary "
                 "WHERE semantic_write_seen OR external_effect_admitted)")
        require(psql(database, check) == b"1", "S5 cleanup does not own an unused destination")
    created = find_bucket(attempt.name)
    if created:
        allow_bucket(created["id"])
        remove_bucket(created["id"], destination | {"bucket": attempt.name})
    psql("checklist_2b", "DROP DATABASE IF EXISTS " + identifier(database))
    return {"attempt": attempt.name, "discarded": True}


def psql(database, statement):
    return run(["psql", "-XwqAt", "-v", "ON_ERROR_STOP=1", "-d", database, "-c", statement]).strip()


def run(args):
    return subprocess.run(args, stdout=subprocess.PIPE, check=True, timeout=120).stdout


def source(root, preserved):
    path = root / "synthetic"
    run([sys.executable, "-B", HERE.parent / "7Ab/make_projection.py", path, "exportable-move-bounds", preserved])
    preserved.mkdir(mode=0o700)
    shutil.copyfile(path / "capture/database.sqlite", preserved / "checklist.sqlite")
    shutil.copytree(path / "capture/managed", preserved / "managed", symlinks=True)


def key_pair(root, name):
    private = root / (name + ".pem")
    run(["openssl", "ecparam", "-name", "prime256v1", "-genkey", "-noout", "-out", private])
    private.chmod(0o600)
    point = run(["openssl", "ec", "-in", private, "-pubout", "-outform", "DER"])[-65:]
    public = root / (name + ".point")
    public.touch(mode=0o600, exist_ok=False)
    public.write_bytes(point)
    return private, public, point.hex()


def confirm(owner_key, proof):
    statement = {"destination": proof["statement"]["destination"], "owner_device": OWNER,
                 "owner_generation": 1, "verification_digest": list(bytes.fromhex(sha(canonical(proof)))),
                 "expires_at": "2000-01-01T00:00:00Z"}
    message = canonical(["checklist-private-move-v1", "owner-cutover-approval", statement])
    return {"statement": statement, "signature": list(sign_p256(owner_key, message))}


@contextmanager
def signing_endpoint(root, owner_key):
    cert, key = root / "signer-cert.pem", root / "signer-tls.pem"
    subprocess.run(["openssl", "req", "-x509", "-nodes", "-newkey", "rsa:2048", "-keyout", key, "-out", cert,
                    "-subj", "/CN=127.0.0.1", "-addext", "subjectAltName=IP:127.0.0.1", "-days", "1"],
                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=True, timeout=15)

    class Signer(BaseHTTPRequestHandler):
        def do_POST(self):
            length = int(self.headers["Content-Length"])
            require(self.path == "/confirm" and 0 < length <= 16 * 1024 * 1024,
                    "invalid synthetic confirmation request")
            decision = canonical(confirm(owner_key, decode(self.rfile.read(length))))
            self.send_response(200)
            self.send_header("Content-Length", str(len(decision)))
            self.end_headers()
            self.wfile.write(decision)

        def log_message(self, _format, *_args):
            pass

    with HTTPServer(("127.0.0.1", 0), Signer) as server:
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.load_cert_chain(cert, key)
        server.socket = context.wrap_socket(server.socket, server_side=True)
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield {"owner_confirmation_ca": str(cert),
                   "owner_confirmation_url": f"https://127.0.0.1:{server.server_port}/confirm"}
        finally:
            server.shutdown()
            thread.join()


def move_phase(root, phase, extras):
    env = os.environ
    work = Path(env["MOVE_VERIFY_WORK"])
    if phase == "source_offline":
        return {"stopped": True, "checkpointed": True, "launch_agent_disabled": True}
    if phase == "capture":
        shutil.copytree(root / "synthetic/capture", env["MOVE_VERIFY_CAPTURE"], symlinks=True)
        shutil.copyfile(root / "synthetic/fence.json", env["MOVE_VERIFY_FENCE"])
        return {"protected_capture_verified": True}
    if phase == "provision":
        return provision(root, work)
    if phase == "discard":
        return discard(root, work)
    if phase == "export":
        run([env["CHECKLIST_5B_SHIM"], "move", "export", "--capture", env["MOVE_VERIFY_CAPTURE"],
             "--fence", env["MOVE_VERIFY_FENCE"], "--fence-sha256", env["MOVE_VERIFY_FENCE_SHA256"],
             "--exporter-build", "s5-forward-fixture", "--output", env["MOVE_VERIFY_BUNDLE"]])
        return {}
    if phase == "preflight_import":
        return decode(run([env["CHECKLIST_3I_SERVER"], "move-import", "preflight",
                           "--bundle", env["MOVE_VERIFY_BUNDLE"],
                           "--manifest-sha256", env["MOVE_VERIFY_MANIFEST_SHA256"]]))
    return import_phase(root, work, phase, extras)


def import_phase(root, work, phase, extras):
    env = os.environ
    operation = {"db_import": "project", "begin_verification": "begin-verification", "promote": "promote"}[phase]
    args = [env["CHECKLIST_3I_SERVER"], "move-import", "--operator-config", root / "operator.json",
            "--bundle", env["MOVE_VERIFY_BUNDLE"], "--manifest-sha256", env["MOVE_VERIFY_MANIFEST_SHA256"],
            "--capture-manifest", Path(env["MOVE_VERIFY_CAPTURE"]) / "manifest.json",
            "--source-fence", env["MOVE_VERIFY_FENCE"], "--source-fence-sha256", env["MOVE_VERIFY_FENCE_SHA256"],
            operation, *extras]
    if phase == "promote":
        args += ["--verification", work / "signed-verification.json", "--owner-approval", work / "owner-approval.json"]
    output = run(args)
    return {} if phase == "promote" else decode(output)


def configure(root):
    env = os.environ
    hook = env.get("CHECKLIST_7AC_GARAGE_DURABILITY_HOOK")
    require(hook, "S5 requires CHECKLIST_7AC_GARAGE_DURABILITY_HOOK for its persistent Garage fixture")
    data_plane()
    preserved = root / "preserved"
    source(root, preserved)
    workspace = root / "workspace"
    workspace.mkdir(mode=0o700)
    verifier, verifier_public, _ = key_pair(root, "verifier")
    owner, owner_public, signing = key_pair(root, "owner")
    _, recovery_public, recovery = key_pair(root, "recovery")
    destination = decode((root / "destination.json").read_bytes())
    write_operator(root, destination, verifier_public, owner_public, recovery_public)
    actions = ("source_offline", "capture", "export", "preflight_import", "provision", "db_import",
               "begin_verification", "promote", "discard")
    script = [sys.executable, "-B", str(Path(__file__).resolve())]
    commands = {phase: [*script, str(root), phase] for phase in actions}
    commands["garage_durability"] = decode(hook)
    database = env["PGDATABASE"]
    require(psql(database, "SELECT to_regclass('checklist.events_2026_12') IS NULL") == b"t",
            "S5 fixture month must be absent before import")
    psql(database, "ALTER DEFAULT PRIVILEGES IN SCHEMA checklist GRANT SELECT ON TABLES TO PUBLIC")
    with postgres() as read:
        grants = acl_digest(read)
    profile = {"scratch": str(workspace), "preserved": {"root": str(preserved), "managed_prefix": "managed/"},
               "commands": commands, "service_role": env["S5_SERVICE_ROLE"], "schema_acl_sha256": grants,
               "owner": {"device": OWNER, "principal": OWNER, "signing_key": signing, "recovery_key": recovery},
               "verifier_key": str(verifier)}
    with signing_endpoint(root, owner) as confirmation:
        write_json(root / "profile.json", profile | confirmation)
        run([sys.executable, "-B", DRIVER, "cutover", "--profile", root / "profile.json"])
    attempt, = workspace.glob("attempt-*")
    publish = (attempt / "cutover.json").read_bytes()
    sync = decode((attempt / "cutover.fsync.json").read_bytes())
    require(sync["marker_sha256"] == sha(publish) and decode(publish)["destination"] == destination,
            "S5 cutover did not publish the exact durable destination")


def write_operator(root, destination, verifier, owner, recovery):
    installation = {key: destination[key] for key in ("server", "incarnation")}
    installation["build"] = list(bytes.fromhex(destination["build"]))
    storage = {key: destination[key] for key in ("endpoint", "region", "bucket")}
    storage |= {"access_key_file": os.environ["CHECKLIST_3I_S3_ACCESS_FILE"],
                "secret_key_file": os.environ["CHECKLIST_3I_S3_SECRET_FILE"]}
    # The near-16 MiB review alone needs nearly 192 MiB for staging plus projection.
    write_json(root / "operator.json", {"destination": installation, "storage": storage,
               "database_url_file": str(root / "postgres"), "staging_budget_bytes": 256 * 1024 * 1024,
               "verification_key_file": str(verifier), "cutover_owner": {"device": OWNER, "principal": OWNER,
               "signing_key_file": str(owner), "recovery_key_file": str(recovery)}})


if __name__ == "__main__":
    root = Path(sys.argv[1])
    if len(sys.argv) == 2:
        configure(root)
    else:
        phase = sys.argv[2]
        result = move_phase(root, phase, sys.argv[3:])
        sys.stdout.buffer.write(canonical(result) + b"\n")
