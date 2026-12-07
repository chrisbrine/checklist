"""Budget the SQL evidence read before the destination exists."""

from dataclasses import dataclass
from decimal import Decimal
from json.encoder import encode_basestring

from evidence import require
from move_limits import LIMITS


@dataclass(frozen=True)
class JsonBody:
    """Keep the projected SQL body until the ledger records its digest."""
    value: object


@dataclass(frozen=True)
class Rendered:
    """A fragment measured without allocating its rendered representation."""
    bytes: int


def quoted_size(value, escaped=False):
    quoted = encode_basestring(value)
    length = len(quoted) if quoted.isascii() else len(quoted.encode())
    if escaped:
        length += quoted.count('"') + quoted.count("\\")
    return length


def delimiters(count):
    return 2 + 2 * max(count - 1, 0)


def rendered_json_size(value, escaped=False):
    """Octets in jsonb::text, with the numeric display scale and separators."""
    if isinstance(value, Rendered):
        return value.bytes
    if isinstance(value, dict):
        return delimiters(len(value)) + sum(quoted_size(key, escaped) + 2 + rendered_json_size(item, escaped)
                                            for key, item in value.items())
    if isinstance(value, (list, tuple)):
        return delimiters(len(value)) + sum(rendered_json_size(item, escaped) for item in value)
    if isinstance(value, str):
        return quoted_size(value, escaped)
    if isinstance(value, Decimal):
        scale = max(-value.as_tuple().exponent, 0)
        whole = max(value.adjusted() + 1, 1) if value else 1
        return whole + (1 + scale if scale else 0) + int(value < 0)
    if type(value) is int:
        return len(str(value))
    require(value is None or type(value) is bool, "value has no PostgreSQL JSON rendering")
    return 5 if value is False else 4


def text_copy(value):
    """Render a ->> result embedded as a JSON string in the outer row."""
    if value is None or isinstance(value, str):
        return value
    return Rendered(2 + rendered_json_size(value, escaped=True))


def hex_string(length):
    return Rendered(2 + 2 * length)


def check_frame(check, table, shape, path=("frame",)):
    verifier_size(check, table, rendered_json_size(shape) + 1, path)


def verifier_size(check, table, length, path):
    limit = LIMITS["verifier_row_bytes"]
    if check.report.frame_sizes is not None:
        check.report.frame_sizes[table] = max(length, check.report.frame_sizes[table])
    if length > limit:
        check.field(path, f"{table} PostgreSQL evidence frame exceeds {limit} bytes", length)
