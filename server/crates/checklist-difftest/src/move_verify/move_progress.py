"""Emit only completed verification work to the local operator."""

from contextlib import contextmanager
import json
import sys
from time import monotonic


class Interrupted(Exception):
    """The operator ended the attempt."""


class PreserveVerification(Exception):
    """The operator closed verification without releasing its attempt."""


_tracking = False
_preservable = False
_promoting = False
_counts = {}
_last_pulse = {}


def emit(phase, done, unit):
    record = {"phase": phase, "done": done, "unit": unit}
    print("MOVE_PROGRESS " + json.dumps(record, separators=(",", ":")), file=sys.stderr, flush=True)


def report(phase, done=1, unit="check"):
    if _tracking and done > 0:
        emit(phase, done, unit)


def pulse(phase, unit, *, every=1024):
    if _tracking:
        done = _counts[phase] = _counts.get(phase, 0) + 1
        now = monotonic()
        if done % every == 0 or now - _last_pulse.get(phase, 0) >= 5:
            _last_pulse[phase] = now
            report(phase, done, unit)


@contextmanager
def tracking():
    global _tracking, _preservable
    _tracking = _preservable = True
    _counts.clear()
    _last_pulse.clear()
    try:
        report("verify-start")
        yield
        report("verify-end")
    finally:
        _tracking = False


def preserve_signal(_signal, _frame):
    if _promoting:
        return
    if _preservable:
        raise PreserveVerification("verification retained at the operator boundary")
    raise Interrupted("move interrupted outside verification")


def enter_promotion():
    global _promoting
    _promoting = True
    emit("promotion-commit-start", 1, "check")
