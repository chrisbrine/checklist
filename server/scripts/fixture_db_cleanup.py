#!/usr/bin/env python3
"""Drop idle fixture databases on a disposable PostgreSQL (CL-775).

  fixture_db_cleanup.py [--min-idle-seconds N] [--quiet-seconds N] [--pattern GLOB]...
                        [--keep GLOB]... [--dry-run] -- PSQL-COMMAND...

PSQL-COMMAND reaches the disposable server as a superuser, for example
`psql postgresql://postgres@127.0.0.1:55438/postgres` or
`docker exec -i <pg-container> psql -h 127.0.0.1 -p <port> -U postgres -d postgres`.

A database is dropped only when its name matches a fixture pattern and no
keep pattern, it is not a template, it has no connections in two samples
taken --quiet-seconds apart, its transaction and tuple counters did not
change between them, and its directory did not change for --min-idle-seconds.
Drops never use FORCE: a database that gains a connection stays. Never point
this at a production or shared long-lived store.
"""

import argparse
import fnmatch
import subprocess
import sys
import time

FIXTURE_PATTERNS = (
    "identity_*", "fixture_*", "sql_plans_*", "retention_upgrade_*", "restored_*", "move_*",
    "isolated_*", "effort_run_*", "core_a_*", "cl2b_*",
)
KEEP_PATTERNS = ("postgres", "template*", "checklist_2b", "differential", "*_tpl_*", "*template*")
SAMPLE_SQL = """
SELECT d.datname,
       (SELECT count(*) FROM pg_stat_activity a WHERE a.datid = d.oid),
       coalesce(s.xact_commit + s.xact_rollback + s.tup_inserted + s.tup_updated + s.tup_deleted, 0),
       coalesce(floor(extract(epoch FROM now() - (pg_stat_file('base/' || d.oid, true)).modification)), -1),
       coalesce(pg_database_size(d.oid), 0)
FROM pg_database d LEFT JOIN pg_stat_database s ON s.datid = d.oid
WHERE NOT d.datistemplate AND d.datallowconn
ORDER BY d.datname
"""
DEFAULT_CHUNK_SIZE = 4
DEFAULT_DROP_BUDGET_SECONDS = 40.0
BUSY_MARKER = "being accessed by other users"


class CleanupError(RuntimeError):
    """psql failed or returned rows this tool cannot read."""


def quote_ident(name):
    return '"' + name.replace('"', '""') + '"'


def run_psql(psql, sql=None, script=None):
    command = [*psql, "-X", "-q", "-v", "ON_ERROR_STOP=1"]
    command += ["-A", "-t", "-F", "\t", "-c", sql] if sql else ["-f", "-"]
    result = subprocess.run(command, input=script, capture_output=True, text=True, timeout=120)
    if sql and result.returncode:
        raise CleanupError(f"psql failed ({result.returncode}): {result.stderr.strip()}")
    return result


def sample(psql):
    """Return {name: (connections, counters, idle_seconds, bytes)}."""
    rows = {}
    for line in run_psql(psql, SAMPLE_SQL).stdout.splitlines():
        if not line.strip():
            continue
        fields = line.split("\t")
        if len(fields) != 5 or not fields[0] or fields[0] in rows:
            raise CleanupError("unexpected or duplicate psql row")
        try:
            rows[fields[0]] = tuple(int(value) for value in fields[1:])
        except (ValueError, IndexError) as error:
            raise CleanupError(f"unexpected psql row {line!r}") from error
    return rows


def matches(name, patterns):
    return any(fnmatch.fnmatchcase(name, pattern) for pattern in patterns)


def candidates(first, second, patterns, keep, min_idle):
    """Return names that are idle fixtures in both samples."""
    chosen = []
    for name, (connections, counters, idle, _size) in sorted(second.items()):
        before = first.get(name)
        if not matches(name, patterns) or matches(name, keep) or before is None:
            continue
        if connections or before[0] or counters != before[1]:
            continue
        if idle < min_idle:
            continue
        chosen.append(name)
    return chosen


def split_remaining(names, remaining):
    """Split remaining names into still-idle and actively connected lists."""
    idle = [name for name in names if name in remaining and not remaining[name][0]]
    busy = [name for name in names if name in remaining and remaining[name][0]]
    return idle, busy


def is_busy_refusal(result, busy):
    return bool(result.returncode and busy and BUSY_MARKER in (result.stderr or ""))


def drop_script(names):
    return "".join(f"DROP DATABASE IF EXISTS {quote_ident(name)};\n" for name in names)


def dropped_from(batch, remaining):
    return [name for name in batch if name not in remaining]


def next_pending(result, pending, idle, busy):
    if not result.returncode and not idle:
        return None
    if is_busy_refusal(result, busy):
        if not idle:
            return None
        if len(idle) < len(pending):
            return idle
    raise CleanupError(f"drop verification failed (psql exit {result.returncode}, "
                       f"{len(idle)} still idle): {(result.stderr or '').strip()}")


def drop_batch(psql, batch):
    """Drop one small batch without FORCE, retrying still-idle rows after a busy refusal."""
    pending = list(batch)
    while pending:
        result = run_psql(psql, script=drop_script(pending))
        remaining = sample(psql)
        idle, busy = split_remaining(pending, remaining)
        pending = next_pending(result, pending, idle, busy)
        if pending is None:
            return dropped_from(batch, remaining)
    return list(batch)


def drop_chunked(psql, names, *, chunk_size=DEFAULT_CHUNK_SIZE,
                 drop_budget=DEFAULT_DROP_BUDGET_SECONDS, clock=time.monotonic):
    """Drop names in bounded chunks; return (dropped, deferred) without FORCE."""
    if not names:
        return [], []
    started = clock()
    dropped = []
    for offset in range(0, len(names), chunk_size):
        if offset > 0 and drop_budget > 0 and (clock() - started) >= drop_budget:
            return dropped, list(names[offset:])
        batch = names[offset:offset + chunk_size]
        dropped.extend(drop_batch(psql, batch))
    return dropped, []


def drop(psql, names):
    """Drop names without FORCE; return the names that are gone afterwards."""
    dropped, _deferred = drop_chunked(psql, names, chunk_size=max(len(names), 1), drop_budget=0)
    return dropped


def parse_args(argv):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--min-idle-seconds", type=int, default=600,
                        help="database directory unchanged this long (default 600)")
    parser.add_argument("--quiet-seconds", type=float, default=30,
                        help="gap between the two activity samples (default 30)")
    parser.add_argument("--pattern", action="append", default=[], help="extra fixture name glob")
    parser.add_argument("--keep", action="append", default=[], help="name glob never dropped")
    parser.add_argument("--max-drops", type=int, default=200, help="drop at most this many per run")
    parser.add_argument("--chunk-size", type=int, default=DEFAULT_CHUNK_SIZE,
                        help="databases dropped per psql invocation (default 4)")
    parser.add_argument("--drop-budget-seconds", type=float, default=DEFAULT_DROP_BUDGET_SECONDS,
                        help="soft wall-clock budget for chunked drops; 0 means unlimited (default 40)")
    parser.add_argument("--dry-run", action="store_true", help="list candidates, drop nothing")
    parser.add_argument("psql", nargs=argparse.REMAINDER, help="-- PSQL-COMMAND...")
    args = parser.parse_args(argv)
    if args.psql[:1] == ["--"]:
        args.psql = args.psql[1:]
    if not args.psql:
        parser.error("give the psql command after --")
    if args.min_idle_seconds < 0 or args.quiet_seconds < 0 or args.max_drops < 0:
        parser.error("idle time, quiet time and drop limit must be nonnegative")
    if args.chunk_size < 1 or args.drop_budget_seconds < 0:
        parser.error("chunk size must be positive and drop budget nonnegative")
    return args


def main(argv=None, sleep=time.sleep, clock=time.monotonic):
    args = parse_args(sys.argv[1:] if argv is None else argv)
    try:
        first = sample(args.psql)
        sleep(args.quiet_seconds)
        second = sample(args.psql)
        chosen = candidates(first, second, (*FIXTURE_PATTERNS, *args.pattern),
                            (*KEEP_PATTERNS, *args.keep), args.min_idle_seconds)[:args.max_drops]
        if args.dry_run:
            size = sum(second[name][3] for name in chosen)
            print(f"would drop {len(chosen)} idle fixture databases ({size // (1 << 20)} MiB): {' '.join(chosen)}")
            return 0
        dropped, deferred = drop_chunked(
            args.psql, chosen, chunk_size=args.chunk_size,
            drop_budget=args.drop_budget_seconds, clock=clock,
        )
        kept = sorted(set(chosen) - set(dropped) - set(deferred))
        size = sum(second[name][3] for name in dropped)
        details = []
        if kept:
            details.append(f"still present (connected or busy): {' '.join(kept)}")
        if deferred:
            details.append(f"deferred {len(deferred)} idle for next pass")
        suffix = f"; {'; '.join(details)}" if details else ""
        print(f"dropped {len(dropped)} idle fixture databases ({size // (1 << 20)} MiB); "
              f"{len(second) - len(dropped)} databases remain{suffix}")
        return 0
    except (CleanupError, OSError, subprocess.TimeoutExpired) as error:
        print(f"fixture_db_cleanup: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
