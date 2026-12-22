"""Recognize Cargo outputs and prove workspace libraries have been superseded."""

from collections import defaultdict
from dataclasses import dataclass, replace
import json
import os
import re
import stat
import tomllib


@dataclass(frozen=True)
class Unit:
    group: tuple
    paths: tuple
    stamps: tuple
    children: tuple
    size: int
    used: float
    proof: tuple = ()


def stamp(path):
    info = path.lstat()
    return info.st_dev, info.st_ino, info.st_mtime_ns, info.st_ctime_ns, info.st_nlink


def regular(path, *, links=False):
    info = path.lstat()
    return stat.S_ISREG(info.st_mode) and (links or info.st_nlink == 1) and info.st_uid == os.getuid()


def verified_files(binary, dep, fingerprint, marker, *, links=False):
    if not fingerprint.is_dir() or fingerprint.is_symlink() or not dep.exists():
        return []
    if fingerprint.lstat().st_uid != os.getuid():
        return []
    expected = {marker, marker + ".json", "dep-" + marker, "invoked.timestamp"}
    children = list(fingerprint.iterdir())
    if {child.name for child in children} != expected:
        return []
    if not regular(binary, links=links) or not all(regular(p) for p in [dep, *children]):
        return []
    return sorted(children)


def child_stamps(children):
    return tuple((child.name, stamp(child)) for child in children)


LIBRARY = re.compile(r"lib(checklist_[a-z0-9_]+)-([0-9a-f]{16})\.rmeta")
CONFIG = ("rustc", "features", "declared_features", "profile", "target", "path",
          "rustflags", "config", "compile_kind")


def workspace(server):
    """Only the explicit glob and default Rust library layout used by this workspace."""
    manifest = server / "Cargo.toml"
    if not manifest.is_file() or manifest.is_symlink():
        return {}
    root = (manifest, stamp(manifest))
    spec = tomllib.loads(manifest.read_text()).get("workspace", {})
    if spec.get("members") != ["crates/*"] or spec.get("exclude"):
        return {}
    members = {}
    for path in server.glob("crates/checklist-*/Cargo.toml"):
        if path.resolve() != path or not (path.parent / "src/lib.rs").is_file():
            continue
        membership = (root, (path, stamp(path)))
        data = tomllib.loads(path.read_text())
        package = data.get("package", {})
        name = path.parent.name
        if package.get("name") == name and package.get("autolib", True) and "lib" not in data:
            members[name] = (path.parent, membership)
    return members


def read_output(path, prefix=None):
    # Inventory must not manufacture recent accesses or follow a replacement.
    flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_NOATIME | os.O_NONBLOCK
    with os.fdopen(os.open(path, flags), "rb") as stream:
        info = os.fstat(stream.fileno())
        if not stat.S_ISREG(info.st_mode):
            return b""
        if prefix:
            return stream.read(prefix)
        if not 0 < info.st_size <= 1024 * 1024:
            return b""
        return stream.read(info.st_size)


def configuration(folder, marker):
    if not re.fullmatch(b"[0-9a-f]{16}", read_output(folder / marker)):
        return None
    if not (folder / ("dep-" + marker)).stat().st_size:
        return None
    try:
        data = json.loads(read_output(folder / (marker + ".json")))
        expected = f"debug/.fingerprint/{folder.name}/dep-{marker}"
        if data["local"][0]["CheckDepInfo"]["dep_info"] != expected:
            return None
        # The fingerprint digest of each dependency varies across rebuilds.
        deps = [(ident, name, public) for ident, name, public, _ in data["deps"]]
        return json.dumps([[data[k] for k in CONFIG], deps], sort_keys=True)
    except (ValueError, IndexError, KeyError, TypeError):
        return None


def consistent_rules(lines, files, targets):
    expected = {os.fsencode(f"{p}: ") + b" ".join(files) for p in targets}
    phony = {name + b":" for name in files}
    rules = [line for line in lines if line and not line.startswith(b"#") and line not in phony]
    return len(rules) == len(expected) and set(rules) == expected


def inputs(crate, dep, outputs):
    prefix = f"crates/{crate.name}/src/"
    # Cargo lists the same inputs for the depfile and every emitted artifact.
    lines = read_output(dep).splitlines()
    if not lines or not lines[0].startswith(os.fsencode(f"{dep}: {prefix}lib.rs")):
        return ()
    files = lines[0][len(os.fsencode(f"{dep}: ")):].split()
    if files[0] != os.fsencode(prefix + "lib.rs"):
        return ()
    if not consistent_rules(lines, files, (dep, *outputs)):
        return ()
    return tuple(os.fsdecode(f) for f in files if f.startswith(os.fsencode(prefix)) and f.endswith(b".rs"))


def artifacts(meta):
    archive = meta.with_suffix(".rlib")
    outputs = (meta, archive) if archive.exists() or archive.is_symlink() else (meta,)
    if not all(regular(p, links=True) and p.stat().st_size for p in outputs):
        return ()
    return outputs


def library(meta, member, target, suffix):
    crate, membership = member
    profile = meta.parent.parent
    folder = profile / ".fingerprint" / f"{crate.name}-{suffix}"
    marker = f"lib-{target}"
    dep = meta.parent / f"{target}-{suffix}.d"
    children = verified_files(meta, dep, folder, marker, links=True)
    if not children or not (outputs := artifacts(meta)):
        return None
    paths = (folder, dep, *outputs)
    stamps = tuple(map(stamp, paths))
    contents = child_stamps(children)
    key = configuration(folder, marker)
    sources = inputs(crate, dep, outputs)
    if not key or not sources:
        return None
    changed = [*stamps, *(item for _, item in contents)]
    used = max(*(p.stat().st_atime for p in (*paths[1:], *children)), *(max(item[2:4]) / 1e9 for item in changed))
    unit = Unit((crate.name, len(outputs), key), paths, stamps, contents,
                sum(p.stat().st_size for p in outputs), used, membership)
    return unit, sources


def evidence(unit):
    return (*zip(unit.paths, unit.stamps), *((unit.paths[0] / n, s) for n, s in unit.children))


def completed(unit):
    return max(s[2] for _, s in evidence(unit))


def changed_input(server, files, after, before, cache):
    for name in files:
        if name not in cache:
            path = server / name
            cache[name] = (path, stamp(path)) if path.resolve() == path and path.is_file() else None
        entry = cache[name]
        if entry and after < entry[1][2] < before:
            return entry
    return None


def valid_outputs(unit):
    signatures = (b"rust", b"!<arch>\n")
    return all(read_output(path, len(sig)) == sig for path, sig in zip(unit.paths[2:], signatures))


def witness(unit):
    # Cargo can reuse old metadata. A newer marker alone does not prove
    # the outputs were produced by this invocation. Require both timestamps.
    members = dict(unit.children)
    invoked = members["invoked.timestamp"][2]
    finish = min(s[2] for name, s in unit.children if name.startswith("lib-"))
    return all(invoked <= s[2] <= finish for s in unit.stamps[2:]) and valid_outputs(unit)


def disposable(unit):
    # A linked current output may be a witness but is never moved.
    return all(s[4] == 1 for s in unit.stamps[2:]) and valid_outputs(unit)


def superseded(server, group, cutoff, cache):
    if len(group) < 3:
        return
    newest, second, *rest = sorted(group, key=lambda pair: completed(pair[0]), reverse=True)
    recent, sources = newest
    if not witness(recent) or not witness(second[0]):
        return
    invoked = min(dict(u.children)["invoked.timestamp"][2] for u in (recent, second[0]))
    shared = set(sources).intersection(second[1])
    for old, files in rest:
        if old.used >= cutoff or completed(old) >= invoked:
            continue
        # Newer suffixes alone can be distinct, still-current dependency graphs.
        # Require an actual Rust input rewritten after this build and compiled again.
        source = changed_input(server, shared.intersection(files), completed(old), invoked, cache)
        if source and disposable(old):
            proof = (*old.proof, source, *evidence(recent), *evidence(second[0]))
            yield replace(old, proof=proof)


def inventory(profile, members):
    packages = defaultdict(list)
    for path in (profile / "deps").glob("libchecklist_*.rmeta"):
        match = LIBRARY.fullmatch(path.name)
        if match and (member := members.get(match[1].replace("_", "-"))) and regular(path, links=True):
            packages[member].append((path, member, *match.groups()))
    return packages.values()


def library_candidates(profile, cutoff):
    server = profile.parent.parent
    groups = defaultdict(list)
    for entries in inventory(profile, workspace(server)):
        if not any(path.lstat().st_ctime < cutoff and regular(path) for path, *_ in entries):
            continue
        for args in entries:
            if pair := library(*args):
                groups[pair[0].group].append(pair)
    cache = {}
    return [unit for group in groups.values() for unit in superseded(server, group, cutoff, cache)]
