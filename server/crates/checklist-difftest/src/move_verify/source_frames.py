"""Measure the sealed wire before any destination is provisioned."""

import os

from evidence import canonical, decode, exact, require, wire_tokens
from move_limits import LIMITS
from source_preflight import Refusals, exceeds_depth


def sealed_size(check, table, row, label, raw):
    key = frame_key(table, row)
    identity = LIMITS["staged_identity_bytes"]
    key_upper = 32 + 6 * sum(len(value.encode()) for value in key if isinstance(value, str))
    if key_upper > identity:
        length = len(canonical([table, key]))
        if length > identity:
            check.field(("key",), f"staged identity exceeds {identity} bytes", length)

    # Compact output cannot grow the raw JSON token bytes. The envelope,
    # typed text fields, and fixed replacement bodies are charged separately.
    raw_bytes = len(raw) if isinstance(raw, bytes) else 0
    text_bytes = sum(len(value.encode()) for value in row.values() if isinstance(value, str))
    limit = LIMITS["sealed_line_bytes"]
    nesting = LIMITS["json_nesting"]
    may_be_deep = raw is not None and count_openers(raw) >= nesting - 1
    may_be_large = raw_bytes + 6 * text_bytes + 512 > limit
    if not may_be_deep and not may_be_large:
        return
    original = wire_tokens(raw) if raw is not None else row.get("value")
    line = projected_line(table, row, label, original, raw_bytes)
    if may_be_large:
        length = len(canonical(line)) + 1
        if length > limit:
            check.field(("frame",), f"sealed line exceeds {limit} bytes", length)
    if may_be_deep and exceeds_depth(line["body"], nesting):
        check.field(("frame",), f"sealed JSON exceeds nesting bound {nesting}", raw_bytes)


def projected_line(table, row, label, original, raw_bytes):
    from streams import (EXCLUDED_METADATA, ORDERED, UNKNOWN_EVENT, command_projection,
                         event_projection, portable_wire, project_source)

    line = dict(key=frame_key(table, row), revision=None, source_epic_payload=None, source_ordinal=None)
    if table == "records":
        data = project_source(original, "record", row["type"])
        ordered = row["type"] in ORDERED or row["type"] == "storage_job" and data.get("cause") == "media_round_delete"
        line.update(revision=portable_wire(row["revision"]), source_ordinal=str(row["rowid"]) if ordered else None,
                    body={"project_id": row["project_id"], "data": data})
    elif table == "events":
        data = event_projection(original, row["kind"])
        fields = ("project_id", "entity_id", "actor", "kind", "occurred_at")
        line["body"] = {name: row[name] for name in fields} | {"data": data}
    elif table == "commands":
        disposition, _, data = command_projection(original)
        line.update(source_ordinal=str(row["rowid"]), body={"legacy_digest": row["digest"], "result": data})
    else:
        data = project_source(original, "metadata")
        if label == "ticket-cleanup-copy-retry-seen:":
            data = original = True
        line["body"] = {"value": data}
    if table in {"records", "events"}:
        line["source_epic_payload"] = "payload_too_large" if raw_bytes > 2_000_000 else "valid"
    if table != "commands":
        disposition = "retained" if exact(original, data) and data is not UNKNOWN_EVENT else "redacted"
        if label in EXCLUDED_METADATA:
            disposition = "excluded"
    line["disposition"] = disposition
    return line


def count_openers(wire):
    return wire.count(b"{") + wire.count(b"[")


def frame_key(table, row):
    from streams import portable_wire

    if table == "commands":
        return [row["principal"], row["command_id"]]
    if table == "events":
        return [portable_wire(row["seq"]), row["id"]]
    return [row["key"] if table == "metadata" else row["id"]]


def check_sealed_streams(directory, manifest):
    """Check generated proof fields and every physical stream at their exact wire size."""
    report = Refusals()
    limit = LIMITS["sealed_line_bytes"]
    nesting = LIMITS["json_nesting"]
    for family in manifest["families"]:
        if not family.get("path"):
            continue
        with directory.regular(family["path"]) as stream:
            ordinal = 0
            while part := stream.readline(limit + 1):
                ordinal += 1
                size = len(part)
                while not part.endswith(b"\n") and len(part) == limit + 1:
                    part = stream.readline(limit + 1)
                    size += len(part)
                require(part.endswith(b"\n"), "unterminated sealed source frame")
                if size > limit:
                    report.field(family["label"], (ordinal,), ("frame",),
                                 f"sealed line exceeds {limit} bytes", size)
                elif count_openers(part) >= nesting and exceeds_depth(decode(part)["body"], nesting):
                    report.field(family["label"], (ordinal,), ("frame",),
                                 f"sealed JSON exceeds nesting bound {nesting}", size)
    report.finish()



def read_export_manifest(directory):
    limit = LIMITS["manifest_bytes"]
    with directory.regular("manifest.json") as stream:
        size = os.fstat(stream.fileno()).st_size
    if size > limit:
        report = Refusals()
        report.field("manifest", ("manifest.json",), ("bytes",), f"sealed manifest exceeds {limit} bytes", size)
        report.finish()
    return directory.json("manifest.json", limit)
