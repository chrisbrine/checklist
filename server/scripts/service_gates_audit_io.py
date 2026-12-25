"""Symlink-safe atomic I/O, canonical hashing, and toolchain helpers for gate audits."""

from contextlib import contextmanager
import errno
from hashlib import file_digest, sha256
import json
import os
from pathlib import Path
import re
import stat
from uuid import uuid4

MAX_RECEIPT_BYTES = 65536
MAX_RETAINED_RECEIPTS = 64
RECEIPT_FILE_RE = re.compile(r"^[0-9a-f]{64}\.json$")
IMAGE_ID_RE = re.compile(r"^sha256:([0-9a-f]{64})$")
CHANNEL_RE = re.compile(r'^\s*channel\s*=\s*"([0-9A-Za-z._-]+)"\s*(?:#.*)?$', re.M)


def parse_toolchain_channel(toolchain_path: Path) -> str:
    """Read the pinned Rust toolchain channel from rust-toolchain.toml."""
    match = CHANNEL_RE.search(toolchain_path.read_text(encoding="utf-8"))
    if not match:
        raise ValueError(f"Could not parse channel from {toolchain_path}")
    return match.group(1)


def compute_rust_image_tag(base_image_id: str, dockerfile_path: Path, toolchain_path: Path) -> str:
    """Compute a deterministic local image tag keyed by base digest, Dockerfile, and toolchain."""
    if not IMAGE_ID_RE.fullmatch(base_image_id):
        raise ValueError(f"Invalid base image ID: {base_image_id}")
    channel = parse_toolchain_channel(toolchain_path)
    docker_hash = sha256(dockerfile_path.read_bytes()).hexdigest()
    toolchain_hash = sha256(toolchain_path.read_bytes()).hexdigest()
    digest = sha256(f"{base_image_id}\n{docker_hash}\n{toolchain_hash}\n".encode("utf-8")).hexdigest()
    return f"checklist-service-gates-rust:{channel}-{digest[:12]}"


@contextmanager
def open_directory(path: Path, *, create: bool = False):
    """Open path from / with O_NOFOLLOW at every component."""
    target = Path(os.path.abspath(os.fspath(path)))
    flags = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
    parent = os.open(target.anchor, flags)
    try:
        for name in target.parts[1:]:
            try:
                child = os.open(name, flags, dir_fd=parent)
            except FileNotFoundError:
                if not create:
                    raise
                try:
                    os.mkdir(name, 0o700, dir_fd=parent)
                except FileExistsError:
                    pass
                child = os.open(name, flags, dir_fd=parent)
            os.close(parent)
            parent = child
        yield parent
    finally:
        os.close(parent)


def read_regular_file(dir_fd: int, name: str, *, max_bytes: int = MAX_RECEIPT_BYTES) -> bytes:
    """Read a regular, non-symlink, single-link file bounded by max_bytes."""
    fd = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=dir_fd)
    try:
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1 or info.st_size > max_bytes:
            raise ValueError(f"Unsafe or oversized receipt file: {name}")
        with os.fdopen(fd, "rb") as stream:
            fd = -1
            data = stream.read(max_bytes + 1)
    finally:
        if fd >= 0:
            os.close(fd)
    if len(data) > max_bytes:
        raise ValueError(f"Receipt file grew past {max_bytes} bytes: {name}")
    return data


def _unique_object_pairs(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError(f"Duplicate JSON key: {key}")
        result[key] = value
    return result


def parse_strict_json(raw: bytes) -> dict:
    """Decode a UTF-8 JSON object, rejecting duplicate keys and non-objects."""
    data = json.loads(raw.decode("utf-8"), object_pairs_hook=_unique_object_pairs)
    if not isinstance(data, dict):
        raise ValueError("Expected JSON object")
    return data


def canonical_json_bytes(payload: dict) -> bytes:
    """Encode a dict deterministically as compact UTF-8 JSON with trailing newline."""
    text = json.dumps(payload, sort_keys=True, separators=(",", ":"), ensure_ascii=True)
    return (text + "\n").encode("utf-8")


def _check_replaceable_target(dir_fd: int, filename: str) -> None:
    try:
        info = os.lstat(filename, dir_fd=dir_fd)
    except FileNotFoundError:
        return
    if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
        raise ValueError(f"Refusing to replace non-regular or hardlinked target: {filename}")


def write_json_atomic(receipt_dir: Path, filename: str, payload: dict) -> bytes:
    """Write canonical JSON via mode-0600 temp file, fsync, and atomic rename."""
    raw = canonical_json_bytes(payload)
    tmp_name = f".receipt-{os.getpid()}-{uuid4().hex}.tmp"
    with open_directory(receipt_dir, create=True) as dir_fd:
        _check_replaceable_target(dir_fd, filename)
        fd = os.open(tmp_name, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600, dir_fd=dir_fd)
        try:
            with os.fdopen(fd, "wb") as stream:
                fd = -1
                stream.write(raw)
                stream.flush()
                os.fsync(stream.fileno())
            os.replace(tmp_name, filename, src_dir_fd=dir_fd, dst_dir_fd=dir_fd)
            os.fsync(dir_fd)
        except BaseException:
            if fd >= 0:
                os.close(fd)
            try:
                os.unlink(tmp_name, dir_fd=dir_fd)
            except FileNotFoundError:
                pass
            raise
    return raw


def _stale_receipt_names(src_fd: int, keep: int) -> list[str]:
    entries = []
    with os.scandir(src_fd) as listing:
        for item in listing:
            if not RECEIPT_FILE_RE.fullmatch(item.name):
                continue
            info = os.lstat(item.name, dir_fd=src_fd)
            if stat.S_ISREG(info.st_mode):
                entries.append((info.st_mtime_ns, item.name))
    entries.sort(reverse=True)
    return [name for _, name in entries[keep:]]


def retire_old_receipts(receipt_dir: Path, trash_dir: Path | None, *, keep: int = MAX_RETAINED_RECEIPTS) -> int:
    """Move receipts past the newest `keep` entries to same-mount trash (never deletes)."""
    if trash_dir is None:
        return 0
    with open_directory(receipt_dir) as src_fd:
        stale = _stale_receipt_names(src_fd, keep)
        if not stale:
            return 0
        moved = 0
        with open_directory(trash_dir, create=True) as dst_fd:
            if os.fstat(src_fd).st_dev != os.fstat(dst_fd).st_dev:
                return 0
            for name in stale:
                try:
                    os.rename(name, name, src_dir_fd=src_fd, dst_dir_fd=dst_fd)
                    moved += 1
                except OSError as error:
                    if error.errno not in (errno.ENOENT, errno.EXDEV):
                        raise
        return moved


def hash_optional_file(path: Path) -> str | None:
    """Return SHA-256 hex of a file or symlink target, or None if missing."""
    try:
        info = path.lstat()
    except FileNotFoundError:
        return None
    if stat.S_ISLNK(info.st_mode):
        return "symlink:" + sha256(os.fsencode(os.readlink(path))).hexdigest()
    if stat.S_ISREG(info.st_mode):
        with path.open("rb") as stream:
            return file_digest(stream, "sha256").hexdigest()
    raise ValueError(f"Unsupported config file type: {path}")


def _update_entry_hash(digest, rel_path: str, full_path: Path) -> None:
    info = full_path.lstat()
    name_bytes = os.fsencode(rel_path)
    if stat.S_ISLNK(info.st_mode):
        digest.update(b"\xff")
        payload_hash = sha256(os.fsencode(os.readlink(full_path))).digest()
    elif stat.S_ISREG(info.st_mode):
        with full_path.open("rb") as stream:
            payload_hash = file_digest(stream, "sha256").digest()
    else:
        raise ValueError(f"Unsupported audited entry type: {rel_path}")
    digest.update(len(name_bytes).to_bytes(8, "big"))
    digest.update(name_bytes)
    digest.update(payload_hash)


def hash_entries(root: Path, rel_paths: list[str]) -> str:
    """Compute a length-prefixed SHA-256 digest over sorted unique relative paths."""
    digest = sha256()
    for rel_path in sorted(set(rel_paths)):
        _update_entry_hash(digest, rel_path, root / rel_path)
    return digest.hexdigest()


def _include_leaf(name: str, is_pycache: bool, skip_dot_files: bool, allowed_suffixes) -> bool:
    if skip_dot_files and name.startswith("."):
        return False
    if is_pycache and name.endswith((".pyc", ".pyo")):
        return False
    return allowed_suffixes is None or name.endswith(allowed_suffixes)


def _scan_dir(rel_dir: str, full_dir: Path, opts: dict) -> tuple[list[tuple[str, Path]], list[str]]:
    subdirs: list[tuple[str, Path]] = []
    leaves: list[str] = []
    is_pycache = os.path.basename(rel_dir) == "__pycache__"
    with os.scandir(full_dir) as listing:
        entries = sorted(listing, key=lambda item: item.name)
    for entry in entries:
        rel_entry = f"{rel_dir}/{entry.name}"
        info = entry.stat(follow_symlinks=False)
        if stat.S_ISDIR(info.st_mode):
            if not (opts["skip_dot_dirs"] and entry.name.startswith(".")) and rel_entry not in opts["skip_rel_dirs"]:
                subdirs.append((rel_entry, Path(entry.path)))
        elif _include_leaf(entry.name, is_pycache, opts["skip_dot_files"], opts["allowed_suffixes"]):
            leaves.append(rel_entry)
    return subdirs, leaves


def walk_tree(
    root: Path,
    rel_base: str,
    *,
    skip_rel_dirs: frozenset[str] = frozenset(),
    skip_dot_dirs: bool = False,
    skip_dot_files: bool = False,
    allowed_suffixes: tuple[str, ...] | None = None,
) -> list[str]:
    """Walk rel_base under root without following symlinks and return relative paths."""
    base_path = root / rel_base
    try:
        base_info = base_path.lstat()
    except FileNotFoundError:
        return []
    if not stat.S_ISDIR(base_info.st_mode):
        return [rel_base]
    opts = {
        "skip_rel_dirs": skip_rel_dirs,
        "skip_dot_dirs": skip_dot_dirs,
        "skip_dot_files": skip_dot_files,
        "allowed_suffixes": allowed_suffixes,
    }
    found: list[str] = []
    stack = [(rel_base, base_path)]
    while stack:
        rel_dir, full_dir = stack.pop()
        if rel_dir in skip_rel_dirs:
            continue
        subdirs, leaves = _scan_dir(rel_dir, full_dir, opts)
        stack.extend(subdirs)
        found.extend(leaves)
    return found
