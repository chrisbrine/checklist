#!/usr/bin/env python3
"""Docker resource caps for disposable test containers (CL-775).

  disposable_caps.py flags [--role pg|garage|runner] [--memory SIZE] [--tmpfs MOUNT[:OPTS]]...
      Print `docker create`/`docker run` arguments, one per line:
      --memory X --memory-swap TOTAL, --device-write-bps DEVICE:RATE on
      the backing device, and each --tmpfs with a bounded size=. The pg role
      also covers the image volume, labels the container and sets --rm.
  disposable_caps.py describe [--role ROLE] [--memory SIZE]
      Print the caps as one line for logs and performance evidence.
  disposable_caps.py readback (--pid PID | --cgroup DIR)
      Print the applied cgroup v2 io.max, memory.max and memory.swap.max.
  disposable_caps.py bulk-dir [--new] NAME
      Create (mode 0700) and print NAME under the host's HDD bulk test-data
      root; exit 1 when the host has none or it is not writable.
  disposable_caps.py pg-args
      Print `-c SETTING` server arguments that turn off PostgreSQL durability
      (fsync, synchronous_commit, full_page_writes) for disposable servers.

Budgets come from heavy_budget.json (per host). Production compose files
never use this helper.
"""

import argparse
import os
import stat
import sys
from pathlib import Path

import heavy_budget

READBACK_FILES = ("io.max", "memory.max", "memory.swap.max", "memory.peak")
PG_VOLUME = "/var/lib/postgresql"


def device_numbers(path):
    info = os.stat(path)
    if not stat.S_ISBLK(info.st_mode):
        raise heavy_budget.BudgetError(f"write_device {path} is not a block device")
    return os.major(info.st_rdev), os.minor(info.st_rdev)


def disk_for(number, sys_root="/sys"):
    """Return /dev/<disk> for a device number (whole device, not a partition)."""
    entry = Path(sys_root, "dev/block", f"{os.major(number)}:{os.minor(number)}")
    if os.major(number) == 0 or not entry.exists():
        raise heavy_budget.BudgetError(
            f"no block device {os.major(number)}:{os.minor(number)}; set write_device in heavy_budget.json")
    entry = entry.resolve()
    if (entry / "partition").exists():
        entry = entry.parent
    return f"/dev/{entry.name}"


def write_device(budget):
    device = budget["write_device"]
    if device == "auto":
        device = disk_for(os.stat(budget["write_device_probe"]).st_dev)
    device_numbers(device)
    return device


def write_caps(budget):
    """Return [(device, rate)]: the SSD (or auto) device and the HDD bulk device, if any."""
    caps = [(write_device(budget), budget["write_bps"])]
    if budget.get("bulk_write_device"):
        device_numbers(budget["bulk_write_device"])
        caps.append((budget["bulk_write_device"], budget["bulk_write_bps"]))
    for _device, rate in caps:
        heavy_budget.parse_size(rate)
    return caps


def bulk_dir(budget, name, *, new=False):
    """Create and return NAME under the HDD bulk data root, or raise BudgetError."""
    root = budget.get("bulk_data_root")
    if not root or not Path(root).is_dir():
        raise heavy_budget.BudgetError(f"no HDD bulk data root on {budget['host']}")
    if "/" in name or name in ("", ".", ".."):
        raise heavy_budget.BudgetError(f"bulk directory name {name!r} must be one path component")
    path = Path(root, name)
    path.mkdir(mode=0o700, exist_ok=not new)
    if not os.access(path, os.W_OK | os.X_OK):
        raise heavy_budget.BudgetError(f"{path} is not writable by uid {os.getuid()}")
    return path


def pg_args(budget):
    return [part for setting in budget["pg_fast_settings"] for part in ("-c", setting)]


def bounded_tmpfs(spec, default_size, memory_bytes):
    """Return MOUNT:OPTS with a size= no larger than the container memory."""
    mount, _, options = spec.partition(":")
    parts = [part for part in options.split(",") if part]
    sizes = [part.split("=", 1)[1] for part in parts if part.startswith("size=")]
    if not sizes:
        parts.append(f"size={default_size}")
        sizes = [default_size]
    if heavy_budget.parse_size(sizes[-1]) > memory_bytes:
        raise heavy_budget.BudgetError(
            f"tmpfs {mount} size {sizes[-1]} exceeds the container memory; tmpfs pages count toward it")
    return f"{mount}:{','.join(parts)}"


def swap_mib(budget):
    # With equal limits Docker omits MemorySwapMax on its systemd scope.
    # A daemon reload then silently restores unlimited swap on Nalgrove.
    return 1 if budget["host"] == "nalgrove" else 0


def flags(budget, role=None, memory=None, tmpfs=(), write_cap=True):
    """Return the docker arguments for one disposable container."""
    chosen = heavy_budget.role_budget(budget, role)
    memory = memory or chosen["memory"]
    memory_bytes = heavy_budget.parse_size(memory)
    tmpfs_size = chosen["tmpfs_size"]
    if heavy_budget.parse_size(tmpfs_size) > memory_bytes:
        tmpfs_size = memory
    total = memory_bytes + (swap_mib(budget) << 20)
    result = ["--memory", memory, "--memory-swap", str(total)]
    if role == "pg":
        # PG 19 declares the parent even when PGDATA points at a separate bind.
        # Never rely on the caller remembering -v when removing a container.
        result += ["--rm", "--label", "org.checklist.test=1", "--label", "org.checklist.test.role=pg"]
        if not any(spec.partition(":")[0].rstrip("/") == PG_VOLUME for spec in tmpfs):
            tmpfs = [PG_VOLUME, *tmpfs]
    if write_cap and chosen["write_cap"]:
        for device, rate in write_caps(budget):
            result += ["--device-write-bps", f"{device}:{rate}"]
    for spec in tmpfs:
        result += ["--tmpfs", bounded_tmpfs(spec, tmpfs_size, memory_bytes)]
    return result


def describe(budget, role=None, memory=None):
    chosen = heavy_budget.role_budget(budget, role)
    writes = ", ".join(f"{rate}/s on {device} ({':'.join(map(str, device_numbers(device)))})"
                       for device, rate in write_caps(budget)) if chosen["write_cap"] else "none"
    return (f"caps on {budget['host']}: write {writes}, "
            f"memory {memory or chosen['memory']}, swap {swap_mib(budget)} MiB, "
            f"tmpfs size {chosen['tmpfs_size']} by default (never above memory)")


def cgroup_of(pid):
    for line in Path(f"/proc/{pid}/cgroup").read_text().splitlines():
        hierarchy, _, path = line.split(":", 2)
        if hierarchy == "0":
            return Path("/sys/fs/cgroup" + path)
    raise heavy_budget.BudgetError(f"process {pid} has no cgroup v2 entry")


def readback(cgroup):
    """Return {file: value} for the cap files present in a cgroup v2 directory."""
    values = {}
    for name in READBACK_FILES:
        path = Path(cgroup, name)
        if path.exists():
            values[name] = path.read_text().strip() or "(empty)"
    if not values:
        raise heavy_budget.BudgetError(f"no cgroup v2 cap files under {cgroup}")
    return values


def parse_args(argv):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="action", required=True)
    for name in ("flags", "describe"):
        sub = commands.add_parser(name)
        sub.add_argument("--role", help="container role from heavy_budget.json roles")
        sub.add_argument("--memory", help="memory budget, overriding the role (docker size)")
        if name == "flags":
            sub.add_argument("--tmpfs", action="append", default=[], help="MOUNT[:OPTS] to bound")
            sub.add_argument("--no-write-cap", action="store_true", help="omit --device-write-bps")
    back = commands.add_parser("readback")
    target = back.add_mutually_exclusive_group(required=True)
    target.add_argument("--pid", type=int)
    target.add_argument("--cgroup")
    bulk = commands.add_parser("bulk-dir")
    bulk.add_argument("name")
    bulk.add_argument("--new", action="store_true", help="refuse an existing directory")
    commands.add_parser("pg-args")
    return parser.parse_args(argv)


ACTIONS = {
    "flags": lambda args, budget: flags(budget, args.role, args.memory, args.tmpfs, not args.no_write_cap),
    "describe": lambda args, budget: [describe(budget, args.role, args.memory)],
    "readback": lambda args, _budget: [f"{name}: {value}" for name, value in
                                       readback(args.cgroup or cgroup_of(args.pid)).items()],
    "bulk-dir": lambda args, budget: [str(bulk_dir(budget, args.name, new=args.new))],
    "pg-args": lambda _args, budget: pg_args(budget),
}


def main(argv=None):
    args = parse_args(sys.argv[1:] if argv is None else argv)
    try:
        budget = None if args.action == "readback" else heavy_budget.load()
        print("\n".join(ACTIONS[args.action](args, budget)))
        return 0
    except (OSError, heavy_budget.BudgetError) as error:
        print(f"disposable_caps: {error}", file=sys.stderr)
        return 1 if args.action == "bulk-dir" else 2


if __name__ == "__main__":
    raise SystemExit(main())
