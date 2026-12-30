"""One durable transaction per installation. Prior versions move only by rename."""
import json
import os
import re
import uuid
from contextlib import contextmanager
from pathlib import Path

from channel_client import manifest, require
from stage_release import programs


class Busy(Exception):
    """A later timer tick can safely retry."""


@contextmanager
def lease(path, shared=False):
    if os.name == "nt":
        with windows_lease(path, shared):
            yield
        return
    import fcntl
    with path.open("rb" if shared else "a+b") as handle:
        try:
            kind = fcntl.LOCK_SH if shared else fcntl.LOCK_EX
            fcntl.flock(handle, kind | fcntl.LOCK_NB)
        except BlockingIOError as error:
            raise Busy("lock held") from error
        yield


@contextmanager
def windows_lease(path, shared):
    """Allow concurrent launchers but no writer until every launcher exits."""
    import ctypes
    from ctypes import wintypes as w
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    create = kernel.CreateFileW
    create.argtypes = (w.LPCWSTR, w.DWORD, w.DWORD, w.LPVOID, w.DWORD, w.DWORD, w.HANDLE)
    create.restype = w.HANDLE
    kernel.CloseHandle.argtypes = (w.HANDLE,)
    # GENERIC_READ / FILE_SHARE_READ / OPEN_EXISTING vs exclusive OPEN_ALWAYS.
    handle = create(str(path), 0x80000000, int(shared), None, 3 if shared else 4, 0, None)
    if handle == w.HANDLE(-1).value:
        code = ctypes.get_last_error()
        if code == 32:
            raise Busy("lock held")
        raise ctypes.WinError(code)
    try:
        yield
    finally:
        kernel.CloseHandle(handle)


def sync_directory(folder):
    if os.name != "nt":
        fd = os.open(folder, os.O_RDONLY | os.O_DIRECTORY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)


def save(path, value):
    temp = path.with_name(".state-" + uuid.uuid4().hex)
    with temp.open("x", encoding="utf8") as handle:
        json.dump(value, handle, sort_keys=True)
        handle.flush()
        os.fsync(handle.fileno())
    temp.replace(path)
    sync_directory(path.parent)


def point(root, target):
    link = root / (".next-" + uuid.uuid4().hex)
    link.symlink_to(target.name, target_is_directory=True)
    link.replace(root / "current")
    sync_directory(root)


def regular(path):
    require(path.is_file() and not path.is_symlink(), "expected installed regular file")


def read_state(root, target):
    path = root / ".channel.json"
    regular(path)
    state = json.loads(path.read_bytes())
    require(state["target"] == target, "wrong installation state")
    for stream in manifest.STREAMS:
        floor = state["floors"][stream]
        manifest.integer(floor["sequence"], 0)
        require(re.fullmatch(rf"[0-9]+\.[0-9]+\.[0-9]+-{stream}\.[0-9]{{8}}\.{floor['sequence']}",
                             floor["version"]), "invalid version floor")
    return state


class Layout:
    def __init__(self, config):
        self.root = Path(config["root"])
        self.trash = Path(config["trash"])
        self.target = config["target"]
        self.flat = self.target in (manifest.WINDOWS, manifest.DARWIN)
        self.state = self.root / ".channel.json"
        require(self.root.resolve(strict=True) == self.root and self.trash.is_absolute()
                and self.root.stat().st_dev == self.trash.stat().st_dev
                and self.trash.resolve(strict=True) == self.trash, "need trusted same-volume paths")

    def previous(self):
        if self.flat:
            for name in programs(self.target):
                regular(self.root / name)
            return self.root
        current = self.root / "current"
        require(current.is_symlink() and re.fullmatch(r"release-[A-Za-z0-9_.-]+", os.readlink(current)),
                "expected managed current pointer")
        prior = current.resolve(strict=True)
        require(prior == self.root / os.readlink(current) and prior.is_dir(), "invalid release")
        return prior

    def retire(self, path):
        if path.exists():
            require(path.parent == self.root and not path.is_symlink()
                    and path != self.root, "unsafe retirement")
            path.rename(self.trash / ("checklist-" + uuid.uuid4().hex + "-" + path.name))

    def swap(self, previous, candidate, work):
        if not self.flat:
            point(self.root, candidate)
            return
        for name in programs(self.target):
            # Preserve the exact inode/ACL. ReplaceFile-style atomic rename can
            # fail with sharing violations. Never create a gap in the live name.
            os.link(previous / name, work / (name + ".old"))
            try:
                (candidate / name).replace(self.root / name)
            except PermissionError as error:
                if self.target == manifest.WINDOWS and getattr(error, "winerror", None) in (5, 32, 33):
                    raise Busy("Windows executable in use") from error
                raise
        sync_directory(self.root)

    def restore(self, previous, work):
        if not self.flat:
            point(self.root, previous)
            return
        for name in reversed(programs(self.target)):
            old = work / (name + ".old")
            live = self.root / name
            if old.exists() and not old.samefile(live):
                failed = work / (name + ".failed")
                if not failed.exists():
                    os.link(live, failed)
                old.replace(live)
        sync_directory(self.root)
