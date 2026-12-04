"""Derive exact command deadlines from Swift pruning marks."""

from bisect import bisect_left
from decimal import Decimal
from datetime import datetime, timedelta, timezone
import math

from evidence import decode, require
from record_contract import time, wire_integer


def command_marks(db):
    row = db.execute("SELECT value FROM metadata WHERE key='command_retention_marks'").fetchone()
    if row is None:
        return ()
    marks = decode(row[0])
    require(isinstance(marks, list), "invalid source command retention marks")
    result = []
    previous = (0, -math.inf)
    for mark in marks:
        require(isinstance(mark, list) and len(mark) == 2, "invalid source command retention mark")
        seconds, ordinal = mark
        require(type(seconds) in (int, Decimal, float) and math.isfinite(seconds)
                and type(ordinal) is int and previous[0] <= ordinal < 2**63
                and previous[1] <= seconds, "invalid source command retention order")
        fraction, whole = math.modf(float(seconds) * 1_000_000)
        rounded = int(whole) + (int(math.copysign(1, fraction)) if abs(fraction) >= 0.5 else 0)
        deadline = datetime(1970, 1, 1, tzinfo=timezone.utc) + timedelta(microseconds=rounded, days=30)
        if ordinal > 0:
            result.append((ordinal, time(deadline.isoformat())))
        previous = (ordinal, seconds)
    return tuple(result)


def command_deadline(marks, ordinal):
    if not marks:
        return None
    require(type(ordinal) is str and ordinal.isascii() and ordinal.isdecimal() and wire_integer(ordinal) > 0,
            "command retention requires exact source row order")
    index = bisect_left(marks, (wire_integer(ordinal),))
    return marks[index][1] if index < len(marks) else None
