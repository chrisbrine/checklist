"""Offline Linux supervisor. Persistent storage is never reinitialized on startup."""
import fcntl
import os
import signal
import time
from contextlib import contextmanager
from pathlib import Path

from client import connect
from database import grants, provision_db, sql
from provision import BIN, ROOT, UID, create, digest, save, verify
from services import Stack, provision_objects, wait


def initialize(stack):
    provision_db()
    provision_objects()
    migration = ROOT / "migration"
    # Only the temporary, loopback-only initialization process runs as the
    # application uid at this point. Revoke access before the regular API.
    os.chown(migration, UID["api"], UID["api"])
    os.chown(migration / "database", UID["api"], UID["api"])
    try:
        stack.initialize()
    finally:
        os.chown(migration, 0, 0)
    grants()


def check_identity(doc):
    actual = sql("SELECT server_id, incarnation FROM checklist.installation;")
    if actual.decode() != doc["server_id"] + "|" + doc["store_incarnation"]:
        raise ValueError("database identity mismatch")


def handoff(public):
    operator = ROOT / "operator"
    for name in ("profile", "signature", "public"):
        save(public / name, (operator / name).read_bytes())
        (public / name).chmod(0o644)
    save(public / "pin", digest(operator / "public"))
    (public / "pin").chmod(0o644)


def load(public):
    pin = (public / "pin").read_text()
    doc = verify(public, pin)
    if doc != verify(ROOT / "operator", pin):
        raise ValueError("installation mismatch")
    for name, expected in doc["artifacts"].items():
        if digest(BIN / name) != expected:
            raise ValueError("runtime changed")
    return doc


@contextmanager
def running(public, address, new):
    if new and any(public.iterdir()):
        raise ValueError("refusing to replace an existing handoff")
    doc = create() if new else load(public)
    stack = Stack(doc, address)
    try:
        stack.dependencies(new)
        if new:
            initialize(stack)
        check_identity(doc)
        stack.start()
        connect(doc, "api", address)
        wait(lambda: stack.check() and connect(doc, "edge", address))
        # Finish the bounded edge database handshake before starting another pool.
        stack.start_recovery()
        wait(lambda: stack.check() and sql(
            "SELECT count(*) FROM pg_locks WHERE locktype='advisory' AND granted "
            "AND classid=0x434c AND objid IN (0x33494130,0x33494230) AND objsubid=1;") == b"2", 10)
        if new:
            handoff(public)
        yield stack
    finally:
        stack.close()


def serve():
    os.umask(0o077)
    public = Path("/public")
    lock = os.open(ROOT, os.O_DIRECTORY | os.O_NOFOLLOW)
    fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    signal.signal(signal.SIGTERM, lambda *_: exit_service())
    with running(public, os.environ["LOCAL_ADDRESS"], os.environ["LOCAL_ACTION"] == "new") as stack:
        save(Path("/tmp/ready"), "ready")
        while stack.check():
            time.sleep(1)


def exit_service():
    raise SystemExit(0)


if __name__ == "__main__":
    serve()
