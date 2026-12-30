"""Keep the admitted shim inode across Fleet syncs. No credentials in a release."""

import hashlib
import json
import os
import re
import stat
import subprocess
import tempfile
import uuid
from pathlib import Path

from profile_config import host_config


def fsync_dir(path):
    """Fsync a directory descriptor so atomic renames and creations are durable."""
    fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def protected(path, *, directory=False):
    """All ancestors must be trusted. Follow no symlinks in a root executable path."""
    if not path.is_absolute() or ".." in path.parts:
        raise ValueError("expected an absolute, canonical path")
    for entry in (*reversed(path.parents), path):
        info = entry.lstat()
        expected = stat.S_ISDIR if directory or entry != path else stat.S_ISREG
        if info.st_uid != 0 or info.st_mode & 0o022 or not expected(info.st_mode):
            raise ValueError(f"unsafe ownership, permissions or file type at {entry}")


def verify(binary, pin):
    if not re.fullmatch("[0-9a-f]{64}", pin):
        raise ValueError("invalid client digest")
    protected(binary)
    if not binary.stat().st_mode & 0o001:
        raise ValueError("client is not executable by the agent")
    with binary.open("rb") as handle:
        if hashlib.file_digest(handle, "sha256").hexdigest() != pin:
            raise ValueError("client differs from the approved release")


def private_json(path, value):
    created = False
    try:
        with path.open("x", encoding="utf-8") as handle:
            created = True
            os.fchmod(handle.fileno(), 0o600)
            json.dump(value, handle, indent=2)
            handle.write("\n")
            handle.flush()
            os.fsync(handle.fileno())
    except BaseException:
        if created:
            try:
                path.rename(path.with_name(f".failed-{uuid.uuid4().hex}"))
            except FileNotFoundError:
                pass
        raise
    fsync_dir(path.parent)


def config(directory):
    path = directory / "config.json"
    protected(path)
    return json.loads(path.read_bytes())


def active(root):
    protected(root, directory=True)
    link = root / "current"
    if not link.is_symlink():
        if link.exists():
            raise ValueError("expected the managed release pointer")
        return None
    target = os.readlink(link)
    if not re.fullmatch("release-[a-z0-9_]+", target) or link.lstat().st_uid != 0:
        raise ValueError("unexpected active release")
    current = root / target
    settings = config(current)
    if settings["shim_path"] != str(current / "checklist"):
        raise ValueError("incorrect active executable")
    verify(current / "checklist", settings["shim_sha256"])
    return current


def point(root, directory):
    link = root / f".next-{uuid.uuid4().hex}"
    link.symlink_to(directory.name)
    try:
        link.replace(root / "current")
    except BaseException:
        try:
            link.rename(root / f".failed-{uuid.uuid4().hex}")
        except FileNotFoundError:
            pass
        raise
    fsync_dir(root)


def stage(root, source, profile, pin, prior):
    # rsync replaces the feed by rename. A hard link keeps the exact inode that
    # the host admits and lets the original /shared/bin/checklist work too.
    directory = Path(tempfile.mkdtemp(prefix="release-", dir=root))
    try:
        binary = directory / "checklist"
        os.link(source, binary, follow_symlinks=False)
        configure(directory, profile, pin, prior)
        return directory
    except BaseException:
        directory.rename(root / f".failed-{uuid.uuid4().hex}")
        fsync_dir(root)
        raise


def configure(directory, profile, pin, prior):
    binary = directory / "checklist"
    verify(binary, pin)
    # The read-only broker has a fallback workspace. Give the native client an
    # executable path only for explicitly approved folders, so typos fail closed.
    queries = directory / "queries"
    queries.mkdir()
    for slug in profile["projects"]:
        (queries / slug).symlink_to("../checklist")
    queries.chmod(0o755)
    fsync_dir(queries)
    settings = host_config(profile, directory, pin)
    if prior:
        previous = directory / "checklist.previous"
        os.link(prior / "checklist", previous, follow_symlinks=False)
        old_pin = config(prior)["shim_sha256"]
        verify(previous, old_pin)
        settings["previous_shim"] = {"path": str(previous), "sha256": old_pin}
    private_json(directory / "config.json", settings)
    directory.chmod(0o755)
    fsync_dir(directory)
    fsync_dir(directory.parent)


def restore(root, previous, service):
    if previous:
        point(root, previous)
        service.restart()
    else:
        link = root / "current"
        if link.is_symlink():
            link.rename(root / f".failed-{uuid.uuid4().hex}")
            fsync_dir(root)
        service.stop()


def recover(root, service, registry=None):
    pending = root / "pending"
    if not pending.exists():
        return
    protected(pending)
    transaction = json.loads(pending.read_bytes())
    name = transaction["previous"]
    if name is not None and not re.fullmatch("release-[a-z0-9_]+", name):
        raise ValueError("invalid rollback target")
    if not transaction.get("registry_only"):
        restore(root, root / name if name else None, service)
    if "restore_registration" in transaction:
        if registry is None:
            raise ValueError("registration recovery requires Fleet settings")
        # Fleet removes and re-adds other tools during sync. Even a matching or
        # absent Checklist row cannot prove that an interrupted sync finished.
        registry.register(add=transaction["restore_registration"], force=True)
    pending.rename(root / f".resolved-{uuid.uuid4().hex}")
    fsync_dir(root)


def _activate(root, candidate, unchanged, prior, record, transaction, service, registry):
    if unchanged:
        service.ensure_running()
    else:
        point(root, candidate)
        service.restart()
    if registry is None:
        return
    # A Fleet kit refresh can drop the registry entry while the old
    # release still serves every provider. Restore it on any upgrade.
    transaction["restore_registration"] = registry.inspect() or prior is not None
    private_json(record, transaction)
    record.replace(root / "pending")
    fsync_dir(root)
    registry.register(checked_mount=True)


def switch(root, source, profile, pin, service, registry=None):
    protected(root, directory=True)
    recover(root, service, registry)
    prior = active(root)
    verify(source, pin)
    if registry is not None:
        registry.inspect()  # Reject conflicts before changing the active service.
        registry.check_mount()  # Fail fast on stale bind-mount before staging/restarting.
    unchanged = False
    if prior and source.samefile(prior / "checklist"):
        current = config(prior)
        current.pop("previous_shim", None)
        unchanged = current == host_config(profile, prior, pin)
    candidate = prior if unchanged else stage(root, source, profile, pin, prior)
    record = root / f".resolved-{uuid.uuid4().hex}"
    transaction = {"previous": prior.name if prior else None, "registry_only": unchanged}
    private_json(record, transaction)
    record.rename(root / "pending")
    fsync_dir(root)
    try:
        _activate(root, candidate, unchanged, prior, record, transaction, service, registry)
    except Exception:
        recover(root, service, registry)
        if not unchanged and candidate != active(root):
            candidate.rename(root / f".failed-{uuid.uuid4().hex}")
            fsync_dir(root)
        raise
    (root / "pending").rename(record)
    fsync_dir(root)
    return "current" if unchanged else "updated"


def retire_old(root, current):
    # The current directory also owns the previous admitted inode.
    if current is None or (root / "pending").exists():
        raise ValueError("cannot retire releases while switching")
    for pattern in ("release-*", ".resolved-*", ".failed-*"):
        for path in root.glob(pattern):
            if path != current:
                subprocess.run(["fleet-trash", str(path)], check=True, timeout=15)
