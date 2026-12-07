"""Read-only representability checks for the retained Swift source."""

from collections import Counter
from decimal import Decimal, InvalidOperation
import json
import re

from evidence import Refusal, json_integer, unique
from move_limits import LIMITS


RAW_METADATA = {"incarnation", "ticket-cleanup-first:", "command-operation-purge-epoch",
                "command-operation-purge-epoch:", "ticket-cleanup-backup-seen:", "triage-note-cutover:"}
RECORD_LIMIT = LIMITS["source_refusal_entries"]
BAD_TEXT = re.compile(r"[\0\ud800-\udfff]")
SOURCE_COLUMNS = {
    "records": "type id project_id revision rowid data",
    "events": "id project_id entity_id actor kind occurred_at seq data",
    "commands": "principal command_id digest rowid result",
    "metadata": "key value",
}


def source_key(value):
    if isinstance(value, bytes):
        try:
            return value.decode("utf-8")
        except UnicodeDecodeError:
            return {"utf8_hex": value.hex()}
    return value


def pointer(path):
    return "/" + "/".join(str(part).replace("~", "~0").replace("/", "~1") for part in path)


class Refusals:
    def __init__(self, *, measure=False):
        self.entries = []
        self.total = 0
        self.counts = Counter() if measure else None
        self.text_cells = Counter() if measure else None
        self.frame_sizes = Counter() if measure else None

    def field(self, kind, ident, path, reason, size, *, member=False):
        self.total += 1
        if self.counts is not None:
            from streams import registry
            fields = registry("fields.txt") | registry("backup-fields.txt")
            names = tuple("[]" if type(part) is int else part if index == 0 or part in fields else "*"
                          for index, part in enumerate(path))
            self.counts[kind, "/".join(names), reason] += 1
        if len(self.entries) < RECORD_LIMIT and self.counts is None:
            self.entries.append({"kind": kind, "id": list(ident), "path": pointer(path),
                                 "member": member, "reason": reason, "bytes": size})

    def finish(self):
        if self.total:
            raise Refusal("source values cannot be moved: " +
                          json.dumps({"total": self.total, "entries": self.entries},
                                     ensure_ascii=True, separators=(",", ":")))


class RecordCheck:
    def __init__(self, report, kind, ident):
        self.report, self.kind, self.ident = report, kind, ident
        self.start = report.total

    @property
    def valid(self):
        return self.report.total == self.start

    def field(self, path, reason, size, *, member=False):
        self.report.field(self.kind, self.ident, path, reason, size, member=member)

    def text(self, value, path, *, member=False):
        if BAD_TEXT.search(value) is None:
            return
        size = len(value.encode("utf-8", "backslashreplace"))
        if "\0" in value:
            self.field(path, "U+0000", size, member=member)
        if any(0xd800 <= ord(char) <= 0xdfff for char in value):
            self.field(path, "unpaired surrogate", size, member=member)

    def scalar(self, raw, path):
        if isinstance(raw, bytes):
            try:
                raw = raw.decode("utf-8")
            except UnicodeDecodeError:
                self.field(path, "invalid UTF-8", len(raw))
                return None
        if isinstance(raw, str):
            self.text(raw, path)
        return raw

    def document(self, raw, path):
        if raw is None:
            self.field(path, "missing JSON", 0)
            return None
        text = self.scalar(raw, path)
        if text is None or isinstance(text, str) and "\0" in text:
            return None
        if not isinstance(text, str):
            self.field(path, "expected SQLite JSON text", 0)
            return None
        try:
            value = json.loads(text, object_pairs_hook=unique, parse_float=Decimal,
                               parse_int=json_integer, parse_constant=Decimal)
            nesting = LIMITS["json_nesting"]
            if text.count("{") + text.count("[") >= nesting and exceeds_depth(value, nesting):
                self.field(path, f"source JSON exceeds nesting bound {nesting}", len(text.encode("utf-8")))
                return None
            self.members(value, path)
        except (ValueError, InvalidOperation, OverflowError, RecursionError, Refusal):
            self.field(path, "invalid JSON", len(text.encode("utf-8", "surrogatepass")))
            return None
        return value

    def members(self, value, path):
        if isinstance(value, dict):
            for name, item in value.items():
                child = (*path, name)
                self.text(name, child, member=True)
                self.members(item, child)
        elif isinstance(value, list):
            for index, item in enumerate(value):
                self.members(item, (*path, index))
        elif isinstance(value, str):
            self.text(value, path)
        elif type(value) in (int, Decimal) and (reason := numeric_refusal(value)):
            self.field(path, reason, len(str(value)))


def exceeds_depth(value, budget):
    if budget == 0:
        return True
    if isinstance(value, dict):
        return any(exceeds_depth(child, budget - 1) for child in value.values())
    if isinstance(value, list):
        return any(exceeds_depth(child, budget - 1) for child in value)
    return False


def numeric_refusal(value):
    if type(value) is int:
        if -(2**63) <= value < 2**64:
            return None
        value = Decimal(value)
    if not value.is_finite() or not -LIMITS["numeric_fractional_digits"] <= value.as_tuple().exponent <= (2**31 - 1) // 2:
        return "number outside PostgreSQL numeric"
    if value and value.adjusted() >= LIMITS["numeric_integral_digits"]:
        return "number outside PostgreSQL numeric"
    return None


def identity(table, row):
    if table == "records":
        kind = source_key(row["type"])
        from record_contract import FAMILIES
        return kind if isinstance(kind, str) and kind in FAMILIES else "records", (source_key(row["id"]),)
    if table == "commands":
        return table, (source_key(row["principal"]), source_key(row["command_id"]))
    name = "key" if table == "metadata" else "id"
    return table, (source_key(row[name]),)


def inspect(db_row, table, report):
    """Decode each source document once and screen retained SQLite cells."""
    from streams import EXCLUDED_METADATA

    kind, ident = identity(table, db_row)
    check = RecordCheck(report, kind, ident)
    prefix = ""
    if table == "metadata":
        if isinstance(ident[0], str):
            name, separator, _ = ident[0].partition(":")
            prefix = name + separator
    decoded = {}
    for name, raw in db_row.items():
        if report.text_cells is not None and isinstance(raw, bytes):
            report.text_cells[table] += 1
        if name == "value" and prefix in EXCLUDED_METADATA | {"ticket-cleanup-copy-retry-seen:"}:
            continue
        if name in ("data", "result") or (name == "value" and prefix not in RAW_METADATA):
            decoded[name] = check.document(raw, (name,))
        else:
            decoded[name] = check.scalar(raw, (name,))
    return check, decoded, prefix


def check_receipt_binding(check, db, table, row, prefix):
    from operation_projection import check_source_error_binding, check_source_error_slot

    if table == "commands" and isinstance(row["result"], dict):
        path = ("result", "command_id")
        proof = check_source_error_binding, (db, row["principal"], row["command_id"], row["digest"], row["result"])
    elif prefix == "command-operation:" and isinstance(row.get("value"), dict):
        path = ("value", "error_result_command_id")
        proof = check_source_error_slot, (db, row["key"], row["value"])
    else:
        return
    check_binding, inputs = proof
    try:
        check_binding(*inputs)
    except Refusal as error:
        check.field(path, str(error), 0)
    except ValueError:
        check.field(path, "invalid SQLite operation receipt proof", 0)


def scan_source(db, *, measure=False):
    """All four retained SQLite families, with no destination or output writes."""
    from destination_limits import check_source
    from joined_limits import JoinedPayloadLimits
    from source_frames import sealed_size

    report = Refusals(measure=measure)
    joined = JoinedPayloadLimits()
    factory = db.text_factory
    db.text_factory = bytes
    try:
        for table, fields in SOURCE_COLUMNS.items():
            names = fields.split()
            document = names[-1]
            for cells in db.execute(f"SELECT {','.join(names)} FROM {table} ORDER BY rowid"):
                raw = dict(zip(names, cells, strict=True))
                check, row, prefix = inspect(raw, table, report)
                if check.valid:
                    if table == "commands" or prefix == "command-operation:":
                        check_receipt_binding(check, db, table, row, prefix)
                    check_source(check, table, row, prefix, joined)
                    document_raw = raw[document] if document in row and prefix not in RAW_METADATA else None
                    sealed_size(check, table, row, prefix, document_raw)
    finally:
        db.text_factory = factory
    joined.finish(report)
    return report
