"""Reconstruct fenced historical generation and ordered project associations."""

from collections import defaultdict

from evidence import require
from record_contract import author_kind


GENERATION_FIELDS = {
    "session": ("id", "authorization_generation"),
    "attempt": ("session_id", "session_authorization_generation"),
    "task_session": ("session_id", "session_authorization_generation"),
    "delivery": ("recipient_session_id", "recipient_authorization_generation"),
    "request": ("requester_session_id", "requester_authorization_generation"),
    "handoff": ("target_session_id", "target_generation"),
    "delegation": ("target_session_id", "target_generation"),
}
ORCHESTRATION_EVENTS = {
    "start", "checkpoint", "finish", "takeover", "resume", "rebound", "taken_over"
}


class Generations:
    def __init__(self):
        self.source = defaultdict(set)
        self.mapped = {}
        self.sessions = set()

    def add(self, session, generation):
        if session is not None and generation is not None:
            require(type(generation) is str, "legacy authorization generation must be opaque text")
            self.source[session].add(generation)

    def observe(self, family, data):
        if family in GENERATION_FIELDS:
            session, generation = GENERATION_FIELDS[family]
            self.add(data.get(session), data.get(generation))
        if family == "session":
            self.sessions.add(data["id"])
        elif family == "group":
            for item in [*(data.get("orchestration_history") or []), data.get("orchestration")]:
                self.orchestration(item)
        elif family == "conversation":
            for session, generation in (data.get("participant_generations") or {}).items():
                self.add(session, generation)

    def orchestration(self, item):
        if item is not None:
            self.add(item.get("session_id"), item.get("session_authorization_generation"))

    def event(self, kind, payload):
        prefix = "triage_orchestration_"
        if kind.startswith(prefix) and kind[len(prefix):] in ORCHESTRATION_EVENTS:
            self.orchestration(payload.get("orchestration"))

    def finish(self):
        self.mapped = {session: {value: index for index, value in enumerate(sorted(values), 2)}
                       for session, values in self.source.items()}

    def lookup(self, session, source, default=1):
        require(source is None or type(source) is str, "legacy authorization generation must be opaque text")
        return self.mapped.get(session, {}).get(source, default)

    def frontier(self, session):
        return 1 + len(self.source.get(session, ()))

    def requester(self, data):
        label, session = data.get("requester"), data.get("requester_session_id")
        kind = author_kind(label)
        if kind == "owner" or session == "human":
            return "owner", None, None
        if kind == "system" or session == "system":
            return "system", None, None
        generation = self.lookup(session, data.get("requester_authorization_generation"), None)
        if session in self.sessions and generation is not None:
            return "worker", session, generation
        return "historical", None, None
