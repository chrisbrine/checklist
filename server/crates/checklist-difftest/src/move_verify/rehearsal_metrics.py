"""Record best-effort clocks and bind evidence to the importer invocation."""

from datetime import datetime, timezone
import resource
import sys
import time

from evidence import Refusal, require
from record_contract import wire_integer


BYTE_FIELDS = ("copy_bytes", "stage_read_bytes", "projection_read_bytes", "payload_bytes",
               "object_read_bytes", "object_write_bytes")
TIMINGS = ("initial_object_copy_ns", "initial_object_verify_ns", "initial_copy_ns",
           "stage_recheck_ns", "database_ns", "final_object_transfer_ns")
WORK = ("bytes", "rows", "copy_rows", "projection_rows", "largest_db_part", "largest_object_part",
        "s3_retries", "rss_bytes", "elapsed_ns", "final_object_bytes", *BYTE_FIELDS, *TIMINGS)


def stamp():
    return {"wall_utc": datetime.now(timezone.utc).isoformat(), "monotonic_ns": str(time.monotonic_ns())}


def rss():
    value = max(resource.getrusage(resource.RUSAGE_SELF).ru_maxrss, resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss)
    return str(value if sys.platform == "darwin" else value * 1024)


def elapsed(start, end):
    if not isinstance(start, dict) or not isinstance(end, dict):
        return None
    try:
        duration = wire_integer(end.get("monotonic_ns")) - wire_integer(start.get("monotonic_ns"))
    except Refusal:
        return None
    return str(duration) if duration >= 0 else None


def step_metrics(output, invocation, manifest):
    require(output.get("invocation") == invocation and output.get("phase") == "db_import"
            and output.get("manifest_sha256") == manifest, "import invocation or manifest measurement differs")
    digest = output.get("digest")
    require(isinstance(digest, str) and len(digest) == 64 and set(digest) <= set("0123456789abcdef"),
            "invalid import outcome digest")
    require(output.get("projection_reused") is False, "fresh destination reused a projection")
    observed = {name: output[name] for name in WORK if name in output}
    return observed | {"projection_reused": False, "digest": digest}
