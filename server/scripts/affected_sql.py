"""SQL plan build-guard gate routing for affected.py (CL-691)."""

import json
import re

SQL_PLAN_GATE = "sql_plans"
_SQLX_ENTRYPOINTS = (
    r"query|query_as|query_scalar|query_with|query_as_with|query_scalar_with|"
    r"raw_sql|query_file|query_file_as|query_file_scalar|query_unchecked|"
    r"query_as_unchecked|query_scalar_unchecked|query_file_unchecked|"
    r"query_file_as_unchecked|query_file_scalar_unchecked"
)
SQLX_CALL_RE = re.compile(
    rf"\b(?:sqlx::(?:{_SQLX_ENTRYPOINTS})|QueryBuilder::new)\b"
    rf"|\buse\s+(?:::\s*)?sqlx\s+as\s+[A-Za-z_]\w*\s*;"
    rf"|\buse\s+(?:::\s*)?sqlx::[^;]*(?:\b(?:{_SQLX_ENTRYPOINTS}|QueryBuilder)\b|\*)[^;]*;",
    re.MULTILINE,
)
_EXCLUDED_MARKERS = (
    "/checklist-difftest/",
    "/checklist-quality/",
    "/checklist-quality-compiler/",
    "/checklist-quality-sql/",
    "/tests/",
    "/benches/",
)
_CATALOG_CACHE = {}


def register_sql_gates(store_packages, database_url, gate_packages, gate_paths, service_gates):
    """Register the production-shaped SQL plan build guard target."""
    gate_packages[SQL_PLAN_GATE] = (
        {store_packages} if isinstance(store_packages, str) else set(store_packages)
    )
    gate_paths[SQL_PLAN_GATE] = ("sql",)
    service_gates[SQL_PLAN_GATE] = (database_url,)


def _catalog_files(root):
    key = root.as_posix()
    if key not in _CATALOG_CACHE:
        catalog = root / "sql" / "catalog.json"
        files = set()
        if catalog.is_file():
            data = json.loads(catalog.read_text(encoding="utf-8"))
            for stmt in data.get("statements", ()):
                for site in stmt.get("sites", ()):
                    rel = site.get("file", "")
                    files.add(rel.removeprefix("server/"))
        _CATALOG_CACHE[key] = frozenset(files)
    return _CATALOG_CACHE[key]


def _has_sqlx_site(root, path):
    if path in _catalog_files(root):
        return True
    candidate = root / path
    if not candidate.is_file():
        return False
    return bool(SQLX_CALL_RE.search(candidate.read_text(encoding="utf-8", errors="ignore")))


def sql_plan_gates(routes, path):
    """Return {sql_plans} when a changed path affects SQL queries, functions, or schema."""
    if SQL_PLAN_GATE not in routes.targets:
        return set()
    if path == "sql" or path.startswith("sql/") or path.endswith(".sql"):
        return {SQL_PLAN_GATE}
    if not (path.startswith("crates/") and path.endswith(".rs")):
        return set()
    if any(marker in f"/{path}" for marker in _EXCLUDED_MARKERS):
        return set()
    return {SQL_PLAN_GATE} if _has_sqlx_site(routes.root, path) else set()
