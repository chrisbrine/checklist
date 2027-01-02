"""In-memory trial. No provider clients or ticket writes."""
import hashlib
import re
from dataclasses import dataclass, replace
from threading import Lock


@dataclass(frozen=True)
class Identity:
    provider: str
    host: str
    scope: str
    immutable_id: str
    generation: int = 0


@dataclass(frozen=True)
class Report:
    key: str
    title: str
    release: int
    identity: Identity | None = None
    fixed: int | None = None
    project: str = "sandbox"
    revision: int = 1
    active: bool = False
    decided: bool = False
    canonical: bool = True

    def material(self):
        evidence = repr((self.title, self.release, self.fixed, self.identity)).encode()
        return self.key, hashlib.sha256(evidence).digest()


@dataclass(frozen=True)
class Handler:
    name: str
    project: str
    readable: frozenset[str]
    writable: frozenset[str]

    def sees(self, report):
        return report.project == self.project and report.key in self.readable

    def controls(self, report):
        return self.sees(report) and report.key in self.writable


def dismissal(handler, left, right):
    if not all(handler.controls(row) for row in (left, right)):
        raise PermissionError
    return handler.name, handler.project, frozenset((left.material(), right.material()))


@dataclass(frozen=True)
class Hint:
    target: Report
    kind: str
    reason: str
    score: float


def words(title):
    return set(re.findall(r"\w+", title.casefold())) - {
        "bug", "report", "on", "with", "during", "after", "of", "from", "again"
    }


def identity_match(query, prior):
    if query.identity and query.identity == prior.identity:
        return Hint(prior, "identity", "Same external item and generation", 2)
    if query.identity and prior.identity:
        if replace(query.identity, generation=prior.identity.generation) == prior.identity:
            return Hint(prior, "regression", "Different generation of same item", 1)
    return None


def compare(query, prior):
    if match := identity_match(query, prior):
        return match
    a, b = words(query.title), words(prior.title)
    shared = a & b
    if not shared:
        return None
    score = len(shared) / len(a | b)
    reason = f"{len(shared)} shared terms out of {len(a | b)}"
    if query.fixed and prior.release > query.fixed:
        return Hint(prior, "regression", f"After fix in {query.fixed}, {reason}", score)
    if prior.fixed and query.release > prior.fixed:
        return Hint(prior, "regression", f"After fix in {prior.fixed}, {reason}", score)
    kind = "duplicate" if score >= 0.75 and len(shared) >= 2 else "related"
    return Hint(prior, kind, reason, score)


def suggest(handler, query, pool, dismissed):
    if not handler.controls(query):
        return []
    hits = []
    for row in pool:
        if row.key == query.key or not handler.controls(row):
            continue
        if dismissal(handler, query, row) in dismissed:
            continue
        if hint := compare(query, row):
            hits.append(hint)
    return sorted(hits, key=lambda h: (-h.score, h.target.key))[:3]


@dataclass(frozen=True)
class Preview:
    handler: Handler
    source: Report
    survivor: Report

    def effect(self):
        return f"Retire {self.source.key}. Keep {self.survivor.key}."


def simulate_accept(preview, handler, source, survivor, *, confirmed=False):
    """Compare the separate confirmation with a fresh, atomic snapshot."""
    if preview != Preview(handler, source, survivor):
        return "refresh"
    for row in (source, survivor):
        if not handler.controls(row) or row.active or row.decided or not row.canonical:
            return "blocked"
    hint = compare(source, survivor)
    if source.key == survivor.key or hint is None:
        return "blocked"
    kind = hint.kind
    if kind != "duplicate":
        return kind
    return "confirmed simulation" if confirmed else preview.effect()


@dataclass(frozen=True)
class Draft:
    identity: Identity
    previous: Identity | None


class Intake:
    """One synthetic project. Immutable Done evidence supplied by the fixture."""

    def __init__(self, done):
        self.done = dict(done)
        self.drafts = {}
        self.lock = Lock()

    def receive(self, item, *, regression=False):
        with self.lock:
            if item in self.done:
                return None
            previous = None
            if item.generation:
                previous = Identity(item.provider, item.host, item.scope,
                                    item.immutable_id, item.generation - 1)
                if item.provider != "Sentry" or not regression or previous not in self.done:
                    return None
            return self.drafts.setdefault(item, Draft(item, previous))
