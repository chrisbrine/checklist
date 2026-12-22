"""Preview or retire superseded Checklist test executables in the shared debug profile.

Run at the start of affected checks. Only Cargo-owned *test* units are candidates.
The Fleet host separately owns idle incremental sessions and interrupted tasks.
"""

import argparse
from collections import defaultdict
from contextlib import ExitStack
from dataclasses import dataclass
import fcntl
import json
import os
from pathlib import Path
import re
import stat
import sys
import tempfile
import time

from service_gates_trash import WORKSPACE_TRASH, _rename_noreplace

SERVER = Path("/workspaces/checklist/server")
PROFILE = SERVER / "target/debug"
LOCKS = (".cargo-lock", ".cargo-build-lock", ".cargo-artifact-lock")
TAG = b"Signature: 8a477f597d28d172789f06886806bc55"
IDLE = 72 * 3600
CAP = 40 * 10**9
BINARY = re.compile(r"([a-zA-Z0-9_]+)-([0-9a-f]{16})")


@dataclass(frozen=True)
class Unit:
    group: tuple
    paths: tuple
    stamps: tuple
    children: tuple
    size: int
    used: float


def stamp(path):
    info = path.lstat()
    return info.st_dev, info.st_ino, info.st_mtime_ns, info.st_ctime_ns, info.st_nlink


def regular(path):
    info = path.lstat()
    return stat.S_ISREG(info.st_mode) and info.st_nlink == 1 and info.st_uid == os.getuid()


def verified_files(binary, dep, fingerprint, marker):
    if not fingerprint.is_dir() or fingerprint.is_symlink() or not dep.exists():
        return []
    if fingerprint.lstat().st_uid != os.getuid():
        return []
    expected = {marker, marker + ".json", "dep-" + marker, "invoked.timestamp"}
    children = list(fingerprint.iterdir())
    if {child.name for child in children} != expected:
        return []
    if not all(regular(p) for p in [binary, dep, *children]):
        return []
    return sorted(children)


def child_stamps(children):
    return tuple((child.name, stamp(child)) for child in children)


def test_unit(binary, name, suffix):
    profile = binary.parent.parent
    library = name.startswith("checklist_")
    package = name.replace("_", "-") if library else "checklist-difftest"
    marker = ("test-lib-" if library else "test-integration-test-") + name
    fingerprint = profile / ".fingerprint" / f"{package}-{suffix}"
    dep = binary.with_suffix(".d")
    children = verified_files(binary, dep, fingerprint, marker)
    if not children:
        return None
    info = binary.lstat()
    if not info.st_mode & 0o111 or not info.st_size:
        return None
    with dep.open("rb") as stream:
        prefix = os.fsencode(f"{dep}: crates/{package}/")
        if stream.read(len(prefix)) != prefix:
            return None
    key = configuration(fingerprint / (marker + ".json"))
    if key is None:
        return None
    paths = (fingerprint, dep, binary)
    stamps = tuple(map(stamp, paths))
    contents = child_stamps(children)
    changed = [*stamps, *(item for _, item in contents)]
    used = max(info.st_atime, *(max(item[2:4]) / 1e9 for item in changed))
    return Unit((package, marker, key), paths, stamps, contents, info.st_size, used)


def configuration(path):
    if path.stat().st_size > 1024 * 1024:
        return None
    try:
        data = json.loads(path.read_bytes())
        return json.dumps([data[k] for k in ("features", "profile", "target", "path", "rustflags", "config")])
    except (ValueError, KeyError, TypeError):
        return None


def candidates(profile, cutoff):
    groups = defaultdict(list)
    size = 0
    for path in (profile / "deps").iterdir():
        match = BINARY.fullmatch(path.name)
        if match and (unit := test_unit(path, *match.groups())):
            groups[unit.group].append(unit)
            size += unit.size
    stale = []
    for group in groups.values():
        newest = sorted(group, key=lambda u: u.stamps[-1][2], reverse=True)
        for unit in newest[2:]:
            if unit.used < cutoff and unit.stamps[-1][2] < newest[1].stamps[-1][2]:
                stale.append(unit)
    return size, stale


def busy(profile):
    prefix = str(profile) + "/"
    for proc in Path("/proc").glob("[0-9]*"):
        try:
            if proc.stat().st_uid != os.getuid() or proc.name == str(os.getpid()):
                continue
            for link in (proc / "cwd", proc / "exe", *(proc / "fd").iterdir()):
                try:
                    value = os.readlink(link)
                except FileNotFoundError:
                    continue
                if value == str(profile) or value.startswith(prefix):
                    return True
            if os.fsencode(prefix) in (proc / "maps").read_bytes():
                return True
        except (FileNotFoundError, ProcessLookupError):
            continue
        except PermissionError:
            return True
    return False


def lock_profile(stack, profile, trash):
    for path in (profile, profile / "deps", profile / ".fingerprint", trash):
        if not path.is_dir() or path.resolve() != path or path.stat().st_dev != profile.stat().st_dev:
            raise ValueError(f"Unexpected build or Trash path: {path}")
    if any(Path(line.split()[4]).is_relative_to(profile)
           for line in Path("/proc/self/mountinfo").read_text().splitlines()):
        raise ValueError(f"Nested mount in {profile}")
    tag = profile.parent / "CACHEDIR.TAG"
    if not regular(tag) or not tag.read_bytes().startswith(TAG):
        raise ValueError(f"Unverified Cargo target: {tag}")
    for name in LOCKS:
        path = profile / name
        if not regular(path):
            raise ValueError(f"Invalid Cargo lock: {path}")
        fd = os.open(path, os.O_RDWR | os.O_NOFOLLOW | os.O_NONBLOCK)
        stack.callback(os.close, fd)
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        fcntl.lockf(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        if not os.path.samestat(os.fstat(fd), path.lstat()):
            raise ValueError(f"Replaced Cargo lock: {path}")


def retire(units, profile, trash):
    holder = Path(tempfile.mkdtemp(prefix="checklist-test-builds-", dir=trash))
    print(f"Retiring test builds from {profile} to {holder}", flush=True)
    for unit in units:
        # Opening without truncation fails with ETXTBSY even for a running
        # binary in a different PID namespace. Hold it through the rename.
        fd = os.open(unit.paths[-1], os.O_WRONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
        try:
            if (tuple(map(stamp, unit.paths)) != unit.stamps
                    or child_stamps(sorted(unit.paths[0].iterdir())) != unit.children
                    or not os.path.samestat(os.fstat(fd), unit.paths[-1].lstat())
                    or os.fstat(fd).st_atime > unit.used):
                raise ValueError(f"Changed before retirement: {unit.paths[-1]}")
            # Fingerprint first. Even an interrupted move forces a rebuild.
            for path in unit.paths:
                destination = holder / path.relative_to(profile)
                destination.parent.mkdir(exist_ok=True)
                if not _rename_noreplace(path, destination):
                    raise OSError("No safe no-replace rename available")
        finally:
            os.close(fd)
    return holder


def sweep(profile, trash, apply, cap, now):
    with ExitStack() as locks:
        try:
            lock_profile(locks, profile, trash)
        except BlockingIOError:
            print("Kept busy Cargo profile (build lock)")
            return
        size, units = candidates(profile, now - IDLE)
        if size <= cap:
            return
        if busy(profile):
            print("Kept busy Cargo profile (process references)")
            return
        amount = sum(unit.size for unit in units)
        print(f"Test executables: {size} bytes, {len(units)} superseded and idle ({amount} bytes)")
        if apply and units:
            retire(units, profile, trash)
        elif not apply:
            for unit in units:
                print(unit.paths[-1])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--apply", action="store_true")
    args = parser.parse_args()
    if Path(__file__).resolve().parent.parent != SERVER or not PROFILE.exists():
        return 0
    if not all((PROFILE / name).exists() for name in LOCKS):
        print("Kept incomplete Cargo profile (missing locks)")
        return 0
    try:
        sweep(PROFILE, WORKSPACE_TRASH, args.apply, CAP if args.apply else 0, time.time())
    except (ValueError, OSError) as error:
        print(f"Test build cleanup failed: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
