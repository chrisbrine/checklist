"""Private evidence I/O shared by the verifier and rehearsal driver."""

from contextlib import contextmanager
from dataclasses import dataclass
from decimal import Decimal
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import stat
import tempfile

from move_progress import pulse


BLOCK = 1024 * 1024


class Refusal(Exception):
    """A safe, machine-readable verification failure."""


def require(condition, label):
    if not condition:
        raise Refusal(label)


def sha(data):
    return hashlib.sha256(data).hexdigest()


def digest_file(stream, limit, copy=None):
    count = 0
    digest = hashlib.sha256()
    while chunk := stream.read(BLOCK):
        count += len(chunk)
        require(count <= limit, "file exceeds sealed length")
        digest.update(chunk)
        if copy is not None:
            copy.write(chunk)
        pulse("hashed-content", "chunks", every=1024)
    return count, digest.hexdigest()


def unique(pairs):
    obj = {}
    for key, value in pairs:
        require(key not in obj, "duplicate JSON member")
        obj[key] = value
    return obj


def decode(data):
    return json.loads(data, object_pairs_hook=unique, parse_float=Decimal, parse_int=json_integer,
                      parse_constant=reject_constant)


def json_integer(token):
    return int(token) if len(token) <= 20 else Decimal(token)


@dataclass(frozen=True)
class NumberToken:
    """The original spelling of a number in the sealed record stream."""

    token: str


def wire_tokens(data):
    return json.loads(data, object_pairs_hook=unique, parse_float=NumberToken, parse_int=NumberToken,
                      parse_constant=reject_constant)


def record_line(data):
    wire = wire_tokens(data)
    require(encode(wire).encode("utf-8", "backslashreplace") + b"\n" == data,
            "noncanonical export line")
    return numeric_values(wire)


def numeric_values(value):
    if isinstance(value, NumberToken):
        return Decimal(value.token) if any(char in value.token for char in ".eE") else json_integer(value.token)
    if isinstance(value, dict):
        return {key: numeric_values(item) for key, item in value.items()}
    if isinstance(value, list):
        return [numeric_values(item) for item in value]
    return value


def reject_constant(_value):
    raise Refusal("nonfinite JSON value")


def number(value):
    if isinstance(value, float):
        value = Decimal(repr(value))
    require(value.is_finite(), "nonfinite canonical number")
    if value == 0:
        return "0"
    negative = "-" if value < 0 else ""
    significand, _, exponent = str(value.copy_abs()).lower().partition("e")
    whole, _, fraction = significand.partition(".")
    digits = (whole + fraction).rstrip("0")
    decimal = len(whole) + int(exponent or "0")
    dropped = len(digits) - len(digits.lstrip("0"))
    digits = digits[dropped:]
    decimal -= dropped
    if 0 < decimal <= 21:
        return negative + digits[:decimal].ljust(decimal, "0") + (
            "." + digits[decimal:] if len(digits) > decimal else ""
        )
    if -5 <= decimal <= 0:
        return negative + "0." + "0" * -decimal + digits
    tail = "." + digits[1:] if len(digits) > 1 else ""
    return negative + digits[0] + tail + f"e{decimal - 1:+d}"


def encode(value):
    """Encode canonical JSON. Object keys use UTF-16 code-unit order."""
    if isinstance(value, dict):
        keys = sorted(value, key=lambda key: key.encode("utf-16-be", "surrogatepass"))
        return "{" + ",".join(encode(key) + ":" + encode(value[key]) for key in keys) + "}"
    if isinstance(value, (list, tuple)):
        return "[" + ",".join(map(encode, value)) + "]"
    if isinstance(value, NumberToken):
        return value.token
    if isinstance(value, (Decimal, float)):
        return number(value)
    if type(value) is int and abs(value) >= 10**21:
        return number(Decimal(value))
    if isinstance(value, bytes):
        return "b" + value.hex()
    return json.dumps(value, ensure_ascii=False, allow_nan=False, separators=(",", ":"))


def canonical(value):
    return encode(value).encode("utf-8", "backslashreplace")


def exact(actual, expected):
    """Compare typed values through one lossless canonical representation."""
    return canonical(actual) == canonical(expected)


def parts(relative):
    result = relative.split("/")
    require(all(part not in ("", ".", "..") for part in result), "invalid relative path")
    return result


def path_is_within(path, root):
    path = Path(path).resolve(strict=True)
    try:
        root_info = Path(root).resolve(strict=True).stat()
    except FileNotFoundError:
        return False
    return any(os.path.samestat(root_info, part.stat()) for part in (path, *path.parents))


def file_id(info):
    return info.st_dev, info.st_ino


def ancestors(path):
    return {file_id(part.stat()) for part in (path, *path.parents)}


def unescape_mount_path(value):
    return os.fsdecode(re.sub(rb"\\([0-7]{3})", lambda m: bytes([int(m[1], 8)]), value))


MOVE_FILESYSTEMS = {"darwin": "apfs", "linux": "ext4"}


def workspace_root():
    if sys.platform == "darwin":
        return Path.home() / "Library/Application Support/Checklist Move"
    return Path("/srv/appdata/checklist/move")


def require_workspace_root(workspace):
    require(path_is_within(workspace.resolve(strict=True).parent, workspace_root()),
            "move workspace must be below the documented root")


def mount_points():
    if sys.platform == "linux":
        with open("/proc/self/mountinfo", "rb") as table:
            for line in table:
                front, back = line.split(b" - ", 1)
                _, _, device, _, target, *_ = front.split()
                yield (Path(unescape_mount_path(target)), back.split()[0].decode("ascii"),
                       os.makedev(*map(int, device.split(b":"))))
        return
    require(sys.platform == "darwin", "move mount topology is unsupported")
    data = os.fsdecode(subprocess.check_output(["/sbin/mount"]))
    for line in data.splitlines():
        device_target, trailer, options = line.rpartition(" (")
        _, delimiter, target = device_target.partition(" on /")
        target = "/" + target
        require(trailer and delimiter and target.startswith("/"), "unrecognized mount entry")
        mount = Path(target)
        yield mount, options.split(",", 1)[0].rstrip(")"), mount.stat().st_dev


def require_move_filesystems(devices, mounts):
    expected = MOVE_FILESYSTEMS.get(sys.platform)
    require(expected is not None, "move mount topology is unsupported")
    for device in devices:
        kinds = {kind for _, kind, mounted_device in mounts if mounted_device == device}
        require(kinds == {expected}, f"move source and workspace require {expected}")


def directory_entries(root_fd):
    """Walk real directory entries without following links or repeating an inode."""
    stack, seen = [()], set()
    device = os.fstat(root_fd).st_dev
    while stack:
        relative = stack.pop()
        fd = Directory.directory(relative, root_fd)
        try:
            info = os.fstat(fd)
            key = file_id(info)
            require(info.st_dev == device, "nested mount in move tree")
            require(key not in seen, "repeated directory identity in move tree")
            seen.add(key)
            with os.scandir(fd) as entries:
                files = []
                for entry in entries:
                    if entry.is_dir(follow_symlinks=False):
                        stack.append((*relative, entry.name))
                    else:
                        files.append(entry)
                yield relative, info, files
            require(identity(os.fstat(fd)) == identity(info), "move directory changed during walk")
        finally:
            os.close(fd)


def tree_ids(path):
    directories, others = set(), set()
    with Directory(path) as root:
        for _, info, entries in directory_entries(root.fd):
            directories.add(file_id(info))
            others.update(file_id(entry.stat(follow_symlinks=False)) for entry in entries)
    return directories, others


def require_disjoint_trees(workspace, preserved):
    work, source = (path.resolve(strict=True) for path in (workspace, preserved))
    work_ancestors, source_ancestors = ancestors(work), ancestors(source)
    message = "move workspace and preserved source must be disjoint"
    require(file_id(work.stat()) not in source_ancestors and file_id(source.stat()) not in work_ancestors, message)
    mounts = list(mount_points())
    require_move_filesystems({work.stat().st_dev, source.stat().st_dev}, mounts)
    work_dirs, work_files = tree_ids(work)
    source_dirs, source_files = tree_ids(source)
    require(not (work_dirs & (source_dirs | source_ancestors) or source_dirs & work_ancestors
                 or work_files & source_files), message)
    owned_dirs = work_dirs | source_dirs
    for mount, _, _ in mounts:
        if mount != Path("/"):
            require(file_id(mount.parent.stat()) not in owned_dirs, "nested mount in move tree")


class Directory:
    """Open directory components and files relative to pinned descriptors."""

    def __init__(self, root):
        root = Path(root)
        require(root.is_absolute() and root.anchor == "/", "absolute directory required")
        self.path = root
        self.fd = self.directory(root.parts[1:])

    @staticmethod
    def directory(components, parent=None):
        flags = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
        current = os.open("/", flags) if parent is None else os.dup(parent)
        try:
            for component in components:
                require(component not in ("", ".", ".."), "invalid directory component")
                opened = os.open(component, flags, dir_fd=current)
                os.close(current)
                current = opened
            return current
        except BaseException:
            os.close(current)
            raise

    @contextmanager
    def parent(self, relative):
        components = parts(relative)
        fd = self.directory(components[:-1], self.fd)
        try:
            yield fd, components[-1]
        finally:
            os.close(fd)

    @contextmanager
    def regular(self, relative):
        with self.parent(relative) as (parent, name):
            flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK
            with os.fdopen(os.open(name, flags, dir_fd=parent), "rb") as stream:
                initial = os.fstat(stream.fileno())
                require(stat.S_ISREG(initial.st_mode), "nonregular input")
                yield stream
                with self.parent(relative) as (reopened, basename):
                    current = os.stat(basename, dir_fd=reopened, follow_symlinks=False)
                require(identity(initial) == identity(current), "input changed while open")

    def link(self, relative):
        with self.parent(relative) as (parent, name):
            initial = os.stat(name, dir_fd=parent, follow_symlinks=False)
            value = os.fsencode(os.readlink(name, dir_fd=parent))
        with self.parent(relative) as (reopened, basename):
            current = os.stat(basename, dir_fd=reopened, follow_symlinks=False)
        require(identity(initial) == identity(current), "link changed while read")
        return value

    def exists(self, name):
        require(len(parts(name)) == 1, "basename required")
        try:
            os.stat(name, dir_fd=self.fd, follow_symlinks=False)
        except FileNotFoundError:
            return False
        return True

    def json(self, relative, limit=512 * BLOCK):
        with self.regular(relative) as stream:
            require(os.fstat(stream.fileno()).st_size <= limit, "JSON exceeds size limit")
            data = stream.read(limit + 1)
        require(len(data) <= limit, "JSON exceeds size limit")
        return decode(data), sha(data)

    def __enter__(self):
        return self

    def __exit__(self, error, *_info):
        try:
            if error is None:
                current = self.directory(self.path.parts[1:])
                try:
                    old, new = os.fstat(self.fd), os.fstat(current)
                    require((old.st_dev, old.st_ino) == (new.st_dev, new.st_ino), "directory root was replaced")
                finally:
                    os.close(current)
        finally:
            os.close(self.fd)


def identity(info):
    return info.st_dev, info.st_ino, info.st_size, info.st_mode, info.st_ctime_ns, info.st_mtime_ns


def checksum(root, relative, expected, copy=None):
    with root.regular(relative) as stream:
        actual = digest_file(stream, expected[0], copy)
    require(exact(actual, expected), "file length or SHA-256 differs")
    return actual


def sync_local(fd):
    if sys.platform == "darwin":
        fcntl.fcntl(fd, fcntl.F_FULLFSYNC)
    else:
        os.fsync(fd)


def write_json(path, value):
    """Publish a complete private record and flush its directory."""
    path = Path(path)
    with Directory(path.parent) as directory:
        state = os.fstat(directory.fd)
        require(state.st_uid == os.geteuid() and not state.st_mode & 0o077, "private output directory required")
        with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as pending:
            pending.write(canonical(value) + b"\n")
            pending.flush()
            sync_local(pending.fileno())
        os.replace(Path(pending.name).name, path.name, src_dir_fd=directory.fd, dst_dir_fd=directory.fd)
        sync_local(directory.fd)

