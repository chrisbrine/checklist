"""Audit the shared projection for source conversions hidden from the dry run."""

from collections import defaultdict
from dataclasses import dataclass
from pathlib import Path
import re
import unittest


IMPORTER = Path(__file__).resolve().parents[3] / "checklist-store-records/src/importer"
PROJECT = IMPORTER / "project"
FUNCTION = re.compile(r"(?m)^[ \t]*(?:pub(?:\([^\n]*?\))?\s+)?(?:async\s+)?fn\s+(\w+)\s*[<(]")
CALL = re.compile(r"\b((?:\w+(?:::|\.))*\w+)\s*\(")
CALLBACK = re.compile(r"[,(]\s*((?:\w+::)*\w+)\s*(?=[,)])")
REEXPORT = re.compile(r"\buse\s+((?:\w+::)+\w+)(?:\s+as\s+(\w+))?\s*;")
IMPL = re.compile(r"(?m)^impl(?:<[^\n{}]*?>)?\s+(\w+)[^\n{}]*\{")
LIVE_BRANCH = re.compile(r"\bif\b[^{};\n]*\.live\(\)[^{};\n]*\{")
CONVERSION = re.compile(r"\b(pg_text|opt_pg_text|text_key|integer|decimal|timestamp|optional_time|legacy_expiry|"
                        r"digest_text|parse_uuid|from_unix_timestamp_nanos|try_from|sql_json|split|payload)\s*\(")


@dataclass(frozen=True)
class Body:
    module: tuple[str, ...]
    line: int
    name: str
    text: str
    owner: str | None = None

    def conversions(self):
        return [f"{'::'.join(self.module)}:{self.line + self.text.count(chr(10), 0, call.start())} "
                f"{self.name} calls {call[1]}" for call in CONVERSION.finditer(self.text)]


def bodies(module, text):
    text = text.split("#[cfg(test)]", 1)[0]
    text = re.sub(r'"(?:[^"\\]|\\.)*"|//[^\n]*', lambda match: "\n" * match[0].count("\n"), text)
    functions = list(FUNCTION.finditer(text))
    starts = [item.start() for item in functions] + [len(text)]
    owners = [(item.end(), closing_brace(text, item.end()), item[1]) for item in IMPL.finditer(text)]
    return [Body(module, text.count("\n", 0, match.end()) + 1, match[1], text[match.end():end],
                 next((owner for first, last, owner in owners if first <= match.start() < last), None))
            for match, end in zip(functions, starts[1:], strict=True)]


def linked(body, name, by_name, aliases):
    module = body.module
    if "." in name:
        receiver, _, function = name.rpartition(".")
        options = by_name[function]
        if receiver == "self":
            methods = [item for item in options if item.owner == body.owner and item.module == module]
            if methods:
                return methods
        namespace = receiver.rsplit(".", 1)[-1]
        members = [item for item in options if item.module[-1] == namespace]
        return members or (options if len(options) == 1 else [])
    namespace, _, function = name.rpartition("::")
    options = by_name[function]
    if not namespace:
        local = [item for item in options if item.module == module and item.owner is None]
        if local:
            return local
        if (module, function) in aliases and aliases[module, function] != name:
            return linked(body, aliases[module, function], by_name, aliases)
        return options if len(options) == 1 else []
    parts = tuple(part for part in namespace.split("::") if part not in ("crate", "importer", "super"))
    if parts and parts[-1][0].isupper():
        return [item for item in options if item.owner == parts[-1]]
    matches = [item for item in options if parts and item.module[-len(parts):] == parts and item.owner is None]
    if matches:
        return matches
    for (at, alias), original in aliases.items():
        if alias == function and parts and at[-len(parts):] == parts:
            return linked(Body(at, 0, "", ""), original, by_name, aliases)
    return []


def closing_brace(text, end):
    depth = 1
    while depth and end < len(text):
        depth += (text[end] == "{") - (text[end] == "}")
        end += 1
    return end


def live_regions(text):
    for branch in LIVE_BRANCH.finditer(text):
        yield branch.end(), closing_brace(text, branch.end())


def audit(modules, root):
    by_name, aliases = defaultdict(list), {}
    for module, text in modules.items():
        aliases.update({(module, alias or name.rsplit("::", 1)[-1]): name for name, alias in REEXPORT.findall(text)})
        for body in bodies(module, text):
            by_name[body.name].append(body)
    pending = [body for body in by_name["check"] if body.module == root]
    reached = set()
    while pending:
        body = pending.pop()
        if body in reached:
            continue
        reached.add(body)
        dry = body.text
        for first, last in reversed(list(live_regions(dry))):
            dry = dry[:first] + "\n" * dry[first:last].count("\n") + dry[last:]
        for call in CALL.findall(dry) + CALLBACK.findall(dry):
            pending.extend(linked(body, call, by_name, aliases))
    sites, missed = [], []
    for definitions in by_name.values():
        for body in definitions:
            calls = body.conversions()
            sites.extend(calls)
            if body not in reached:
                missed.extend(calls)
            for first, last in live_regions(body.text):
                branch = Body(body.module, body.line + body.text.count("\n", 0, first),
                              body.name, body.text[first:last])
                missed.extend(branch.conversions())
    return sites, sorted(set(missed))


class ImportPreflightRoutes(unittest.TestCase):
    def test_refusing_conversion_call_sites_are_in_shared_projection_routes(self):
        paths = [IMPORTER / "project.rs", *sorted(PROJECT.rglob("*.rs"))]
        modules = {path.relative_to(IMPORTER).with_suffix("").parts: path.read_text()
                   for path in paths if not path.stem.endswith("tests")}
        sites, missed = audit(modules, ("project", "preflight"))
        self.assertGreater(len(sites), 100)
        self.assertEqual(missed, [], "call sites outside the shared projection")

    def test_audit_refuses_uncalled_homonyms_and_live_only_conversions(self):
        modules = {("project", "preflight"): "fn check() { first::row(); }",
                   ("project", "first"): "fn row() { pg_text(input); if let Some(db) = target.live() { integer(input); } }",
                   ("project", "second"): "fn row() { digest_text(input); }"}
        _, missed = audit(modules, ("project", "preflight"))
        self.assertEqual(missed, ["project::first:1 row calls integer", "project::second:1 row calls digest_text"])
