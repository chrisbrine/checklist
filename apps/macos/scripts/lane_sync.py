#!/usr/bin/env python3
"""Update a warm build lane in place without deleting anything (CL-703).

Apple's openrsync on adama deletes extra files for real, even with --backup-dir, and unlinks
changed symlinks without backing them up, so a lane never syncs with --delete. Lane entries
that the source no longer has, or whose type changed, move to <scratch>/removed (shallowest
first, so a removed folder moves whole); changed symlinks move to <scratch>/replaced before
rsync runs. `rsync -rlc --backup` then copies the source and moves each regular file it
replaces to <scratch>/replaced. Excluded paths (the warm build folders) are never listed,
moved or compared. The lane must then equal the source, and a non-empty scratch moves to Trash.

  lane_sync.py sync <source> <lane> <scratch> [--exclude REL]... [--retire-to DIR]
  lane_sync.py diff <source> <lane> [--exclude REL]...
"""
import argparse
import contextlib
import fcntl
import filecmp
import os
from pathlib import Path
import subprocess
import sys
import time


def kind(entry):
    if entry.is_symlink():
        return "link"
    if entry.is_dir(follow_symlinks=False):
        return "dir"
    return "file" if entry.is_file(follow_symlinks=False) else "other"


def entries(root, excludes, rel=""):
    """Map each path under root, except excluded subtrees, to its type without following links."""
    found = {}
    with os.scandir(os.path.join(root, rel)) as listing:
        for entry in listing:
            path = f"{rel}/{entry.name}" if rel else entry.name
            if path in excludes:
                continue
            found[path] = kind(entry)
            if found[path] == "dir":
                found.update(entries(root, excludes, path))
    return found


def holds_excluded(path, excludes):
    return any(excluded.startswith(path + "/") for excluded in excludes)


def within(path, moved):
    parts = path.split("/")
    return any("/".join(parts[:end]) in moved for end in range(1, len(parts)))


def stale(source, lane, excludes):
    """Lane paths to move out, shallowest first; a folder holding a build folder is never moved."""
    moved = {}
    for path in sorted(lane, key=lambda value: value.split("/")):
        if lane[path] == source.get(path) or within(path, moved):
            continue
        if holds_excluded(path, excludes):
            if path in source:
                raise ValueError(f"{path} holds a warm build folder but is a {source[path]} in the source")
            continue
        moved[path] = None
    return list(moved)


def same(source_path, lane_path, file_type):
    if file_type == "link":
        return os.readlink(source_path) == os.readlink(lane_path)
    return file_type != "file" or filecmp.cmp(source_path, lane_path, shallow=False)


def differences(source_root, lane_root, excludes):
    """Every added, removed, retyped or changed path between the source and the lane."""
    filecmp.clear_cache()
    source = entries(source_root, excludes)
    lane = entries(lane_root, excludes)
    found = [f"removed {path}" for path in sorted(lane.keys() - source.keys())
             if not (lane[path] == "dir" and holds_excluded(path, excludes))]
    for path in sorted(source):
        if path not in lane:
            found.append(f"added {path}")
        elif lane[path] != source[path]:
            found.append(f"type {path}")
        elif not same(os.path.join(source_root, path), os.path.join(lane_root, path), lane[path]):
            found.append(f"changed {path}")
    return found


def move_out(lane_root, folder, paths):
    for path in paths:
        target = folder / path
        target.parent.mkdir(parents=True, exist_ok=True)
        os.rename(lane_root / path, target)


def retire(scratch, trash):
    """Move a scratch folder that holds anything to Trash under an unused name."""
    if not any(next(child.iterdir(), None) for child in scratch.iterdir()):
        return None
    base = f"checklist-{scratch.name}-{time.strftime('%Y%m%dT%H%M%SZ', time.gmtime())}"
    target = trash / base
    count = 1
    while target.exists() or target.is_symlink():
        count += 1
        target = trash / f"{base}-{count}"
    os.rename(scratch, target)
    return target


def changed_links(source_root, lane_root, source, lane):
    """Symlinks present in both trees whose target changed (openrsync unlinks without backup)."""
    return [
        path for path in sorted(lane)
        if lane[path] == "link" and source.get(path) == "link"
        and os.readlink(lane_root / path) != os.readlink(source_root / path)
    ]


@contextlib.contextmanager
def mac_deploy_lease(lane_root):
    """Hold .mac-deploy.lock during sync unless deploy_mac_remote.sh already holds the lease."""
    lock_path = lane_root.parent / ".mac-deploy.lock"
    if os.environ.get("FLEET_CHECKLIST_MAC_LEASE_FD") or not lock_path.exists():
        yield
        return
    fd = os.open(lock_path, os.O_RDONLY)
    try:
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError as error:
            raise OSError(
                "Mac deployment holds .mac-deploy.lock; wait for deploy_mac to finish before syncing the warm lane"
            ) from error
        yield
    finally:
        os.close(fd)


def sync(args):
    source_root, lane_root, scratch = (Path(value).resolve() for value in (args.source, args.lane, args.scratch))
    with mac_deploy_lease(lane_root):
        scratch.mkdir(parents=True)
        removed, replaced = scratch / "removed", scratch / "replaced"
        removed.mkdir()
        replaced.mkdir()
        lane_root.mkdir(parents=True, exist_ok=True)
        source_entries = entries(source_root, args.exclude)
        lane_entries = entries(lane_root, args.exclude)
        move_out(lane_root, removed, stale(source_entries, lane_entries, args.exclude))
        move_out(lane_root, replaced, changed_links(source_root, lane_root, source_entries, lane_entries))
        filters = [f"--exclude=/{path}" for path in args.exclude]
        subprocess.run(["rsync", "-rlc", "--backup", f"--backup-dir={replaced}", *filters,
                        f"{source_root}/", f"{lane_root}/"], check=True)
        left = differences(source_root, lane_root, args.exclude)
        if left:
            raise ValueError("lane differs from the source after the sync: " + "; ".join(left[:10]))
        counts = [sum(1 for _ in folder.rglob("*")) for folder in (removed, replaced)]
        where = retire(scratch, Path(args.retire_to)) if args.retire_to else None
        print(f"Lane {lane_root} equals {source_root}; moved {counts[0]} removed and {counts[1]} replaced entries"
              f" to {where or scratch}", flush=True)


def diff(args):
    found = differences(Path(args.source), Path(args.lane), args.exclude)
    for line in found:
        print(line)
    return 1 if found else 0


def parser():
    result = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    modes = result.add_subparsers(dest="mode", required=True)
    for mode in ("sync", "diff"):
        command = modes.add_parser(mode)
        command.add_argument("source")
        command.add_argument("lane")
        if mode == "sync":
            command.add_argument("scratch")
            command.add_argument("--retire-to")
        command.add_argument("--exclude", action="append", default=[], type=lambda value: value.strip("/"))
    return result


def main(argv=None):
    args = parser().parse_args(argv)
    try:
        if args.mode == "diff":
            return diff(args)
        sync(args)
        return 0
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        print(f"Lane sync failed: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
