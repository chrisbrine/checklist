"""Per-host budgets for heavy disposable test jobs (CL-775).

heavy_budget.json holds a default section and per-host overrides. The host
name comes from CHECKLIST_HEAVY_HOST or the short host name. Every scalar
field can be overridden with CHECKLIST_HEAVY_<FIELD> (lists: paths joined with ':').
"""

import json
import os
import re
import socket
import time
from datetime import datetime
from pathlib import Path
from zoneinfo import ZoneInfo

BUDGET_FILE = Path(__file__).with_name("heavy_budget.json")
ENV_PREFIX = "CHECKLIST_HEAVY_"
SIZE = re.compile(r"^([0-9]+)\s*([kmg]?)b?$", re.IGNORECASE)
UNITS = {"": 1, "k": 1 << 10, "m": 1 << 20, "g": 1 << 30}
VANCOUVER = ZoneInfo("America/Vancouver")


class BudgetError(ValueError):
    """The budget file, an override or a size is invalid."""


def stamp(epoch=None):
    """Return a Vancouver wall-clock time such as 2:10:03 PM MST."""
    moment = datetime.fromtimestamp(time.time() if epoch is None else epoch, VANCOUVER)
    return moment.strftime("%-I:%M:%S %p %Z")


def parse_size(text):
    """Return bytes for a Docker size such as 48mb, 4g or 512m."""
    match = SIZE.match(str(text).strip())
    if not match:
        raise BudgetError(f"invalid size {text!r} (use a number with k, m or g)")
    return int(match.group(1)) * UNITS[match.group(2).lower()]


def host_name(env):
    return env.get(ENV_PREFIX + "HOST") or socket.gethostname().split(".", 1)[0]


def _merge(base, override):
    merged = dict(base)
    for key, value in override.items():
        if isinstance(value, dict) and isinstance(merged.get(key), dict):
            merged[key] = _merge(merged[key], value)
        else:
            merged[key] = value
    return merged


def _coerce(name, current, text):
    if isinstance(current, list):
        return [part for part in text.split(os.pathsep) if part]
    if isinstance(current, bool) or not isinstance(current, (int, float)):
        return text
    try:
        value = float(text)
    except ValueError as error:
        raise BudgetError(f"{ENV_PREFIX}{name.upper()}={text!r} is not a number") from error
    return int(value) if isinstance(current, int) and value.is_integer() else value


def _validate_document(document, source):
    if not isinstance(document, dict) or not isinstance(document.get("default"), dict) \
            or not isinstance(document.get("hosts", {}), dict):
        raise BudgetError(f"budget {source} needs a \"default\" object and an optional \"hosts\" object")
    hosts = document.get("hosts", {})
    for name, entry in hosts.items():
        if not isinstance(entry, dict):
            raise BudgetError(f"budget {source} host {name!r} must be an object")
    return document["default"], hosts


def load(env=None, path=None):
    """Return the merged budget for this host, with environment overrides."""
    env = os.environ if env is None else env
    source = Path(path or env.get(ENV_PREFIX + "BUDGET") or BUDGET_FILE)
    try:
        document = json.loads(source.read_text())
    except (OSError, ValueError) as error:
        raise BudgetError(f"cannot read budget {source}: {error}") from error
    defaults, hosts = _validate_document(document, source)
    host = host_name(env)
    budget = _merge(defaults, hosts.get(host, {}))
    for name, value in list(budget.items()):
        override = env.get(ENV_PREFIX + name.upper())
        if override is not None and not isinstance(value, dict):
            budget[name] = _coerce(name, value, override)
    budget["host"] = host
    budget["source"] = str(source)
    return budget


def role_budget(budget, role):
    """Return memory, tmpfs size and write cap use for a container role (or the defaults)."""
    roles = budget.get("roles", {})
    if role and role not in roles:
        raise BudgetError(f"unknown role {role!r} (known: {', '.join(sorted(roles))})")
    chosen = roles.get(role, {}) if role else {}
    return {
        "memory": chosen.get("memory", budget["memory"]),
        "tmpfs_size": chosen.get("tmpfs_size", budget["tmpfs_size"]),
        "write_cap": chosen.get("write_cap", True),
    }
