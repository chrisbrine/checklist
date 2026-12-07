"""Exercise the verifier with the disposable gate's Rust SQL and S3 clients."""

from contextlib import contextmanager
from io import BytesIO
import os
from pathlib import Path
import subprocess

from evidence import canonical, decode, require
from move_limits import LIMITS
from fixture_garage import data_plane
from garage import Garage
from postgres import Postgres


def child(mode):
    binary = Path(os.environ["CHECKLIST_MOVE_FIXTURE_EXE"])
    require(binary.is_absolute(), "absolute synthetic fixture executable required")
    command = [str(binary), "--ignored", "--exact", "move_verify::transport::transport_child", "--nocapture"]
    return command, os.environ | {"CHECKLIST_MOVE_FIXTURE_MODE": mode}


def invoke(mode, data):
    command, env = child(mode)
    return subprocess.run(command, env=env, input=data, capture_output=True, timeout=30)


class Snapshot(Postgres):
    def rows(self, sql):
        self.process.stdin.write(canonical(sql) + b"\n")
        self.process.stdin.flush()
        limit = LIMITS["verifier_row_bytes"]
        while raw := self.process.stdout.readline(limit + len(b"MOVE_ROW ") + 1):
            if raw == b"MOVE_END\n":
                return
            if raw.startswith(b"MOVE_ROW "):
                require(len(raw) - len(b"MOVE_ROW ") <= limit and raw.endswith(b"\n"),
                        "PostgreSQL fixture response exceeds its bound")
                yield decode(raw.removeprefix(b"MOVE_ROW "))
        require(False, "disposable PostgreSQL fixture request failed")


@contextmanager
def postgres():
    command, env = child("read")
    with subprocess.Popen(command, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as process:
        try:
            yield Snapshot(process)
        finally:
            process.stdin.close()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()


class GarageClient:
    def __init__(self, listing):
        self.listing = listing

    def get_paginator(self, name):
        return self.listing.get_paginator(name)

    def list_multipart_uploads(self, **options):
        return self.listing.list_multipart_uploads(**options)

    def get_object(self, *, Bucket, Key):
        result = invoke("garage", canonical({"key": Key}))
        require(result.returncode == 0, "disposable Garage GET failed")
        rows = [decode(raw.removeprefix(b"MOVE_ROW ")) for raw in result.stdout.splitlines()
                if raw.startswith(b"MOVE_ROW ")]
        require(len(rows) == 1, "disposable Garage response missing")
        return {"ContentLength": rows[0]["size"], "Body": BytesIO(bytes(rows[0]["bytes"]))}

    def put_object(self, *, Bucket, Key, Body):
        result = invoke("garage", canonical({"key": Key, "put": list(Body)}))
        require(result.returncode == 0, "disposable Garage PUT failed")


def garage(destination, timeout):
    data_plane()
    client = Garage(destination, timeout).client
    return Garage(destination, timeout, client=GarageClient(client))
