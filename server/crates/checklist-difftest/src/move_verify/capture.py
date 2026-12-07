"""Reread the original Swift capture and match its independent file inventory."""

from contextlib import contextmanager
from dataclasses import dataclass
import re
import fcntl
from itertools import zip_longest
import os
from pathlib import Path
import sqlite3
import sys
from uuid import UUID

from evidence import Directory, canonical, checksum, decode, digest_file, directory_entries, exact, require, sha


from move_limits import LIMITS
from move_progress import pulse
from record_contract import time


def uuid_text(value):
    require(type(value) is str and re.fullmatch(r"[0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}", value),
            "expected a dashed UUID")
    return str(UUID(value))


def collation(left, right):
    a, b = left.encode("utf-8"), right.encode("utf-8")
    return (a > b) - (a < b)


CAPTURE_TABLES = frozenset({"metadata", "records", "commands", "events", "cursors", "sqlite_sequence"})
READ_FUNCTIONS = frozenset({"count", "coalesce", "json_extract", "json_valid", "max", "typeof"})
DELIVERY_INDEXES = {"records_delivery_message", "records_delivery_recipient_generation"}


def authorize_capture_read(action, first, second, database, source):
    if source is not None:
        return sqlite3.SQLITE_DENY
    if action == sqlite3.SQLITE_SELECT:
        return sqlite3.SQLITE_OK
    plain_read = database == "main" or (database is None and second == "")
    if action == sqlite3.SQLITE_READ and plain_read and (first in CAPTURE_TABLES or first == "sqlite_master"):
        return sqlite3.SQLITE_OK
    if action == sqlite3.SQLITE_FUNCTION and second in READ_FUNCTIONS:
        return sqlite3.SQLITE_OK
    if action == sqlite3.SQLITE_PRAGMA and first in {"user_version", "table_list"} and second is None:
        return sqlite3.SQLITE_OK
    return sqlite3.SQLITE_DENY


def configure_capture_read(db):
    db.execute("PRAGMA query_only=ON")
    db.execute("PRAGMA trusted_schema=OFF")
    try:
        db.execute("SELECT name FROM sqlite_schema LIMIT 1").fetchone()
    except sqlite3.DatabaseError as error:
        reason = str(error)
        if not any(f"malformed database schema ({index}) - unsafe use of json_extract()" == reason
                   for index in DELIVERY_INDEXES):
            raise
        # Earlier SQLite builds do not mark built-in JSON functions innocuous.
        # Still enforce immutable, query-only access and restrict the SQL reader.
        db.execute("PRAGMA trusted_schema=ON")
    db.set_authorizer(authorize_capture_read)
    tables = {(name, kind) for schema, name, kind, *_ in db.execute("PRAGMA table_list")
              if schema == "main" and name != "sqlite_schema"}
    require(tables == {(name, "table") for name in CAPTURE_TABLES}, "SQLite capture requires plain legacy tables")


def check_legacy_identity(db, manifest, marker):
    schema, = db.execute("PRAGMA user_version").fetchone()
    require(exact(schema, 6) and exact(manifest["schema"], 6), "SQLite schema differs")
    identities = dict(db.execute("SELECT key,value FROM metadata WHERE key IN ('store_identity','incarnation')"))
    info = decode(identities["store_identity"])
    require(
        exact(info, {
            "format_version": 1, "database_generation": 1, "logical_store_id": uuid_text(manifest["storeID"]),
            "incarnation": uuid_text(marker["source_incarnation"]), "schema_revision": schema, "state": "ready",
        }) and uuid_text(identities["incarnation"]) == info["incarnation"],
        "SQLite identity differs from capture and fence",
    )
    return schema


@dataclass(frozen=True)
class Capture:
    root: Path
    manifest: dict
    manifest_sha: str
    marker: dict
    fence_sha: str

    def fingerprint(self):
        return sha(canonical({
            "store_id": self.manifest["storeID"],
            "capture_operation_id": self.manifest["operationID"],
            "capture_manifest_sha256": self.manifest_sha,
            "sqlite_sha256": self.manifest["databaseSHA256"],
            "sqlite_bytes": str(self.manifest["databaseSize"]),
        }))

    def file_proof(self):
        return self.manifest["databaseSize"], self.manifest["databaseSHA256"]

    @contextmanager
    def sqlite(self):
        with Directory(self.root) as directory, directory.regular("database.sqlite") as stream:
            check_sidecars(directory)
            require(exact(digest_file(stream, self.file_proof()[0]), self.file_proof()), "SQLite file digest differs")
            with read_legacy_file(stream, captured=True) as db:
                check_legacy_identity(db, self.manifest, self.marker)
                yield db
            check_sidecars(directory)

    def material(self, *, defer_database=False, missing_files=(), check_links=True):
        """Hash every declared source byte, including symlink text."""
        with Directory(self.root) as directory:
            check_sidecars(directory)
            require(directory.json("manifest.json", LIMITS["capture_manifest_bytes"])[1] == self.manifest_sha, "capture manifest changed")
            if not defer_database:
                checksum(directory, "database.sqlite", self.file_proof())
            files = read_managed(directory, self.manifest, missing_files=missing_files, check_links=check_links)
        return {"manifest": self.manifest_sha, "fence": self.fence_sha,
                "database": self.file_proof()[1], "managed": sha(canonical(sorted(files))),
                "managed_files": len(files), "managed_bytes": str(sum(row[3] for row in files))}


def check_sidecars(directory, name="database.sqlite"):
    require(not any(directory.exists(name + suffix) for suffix in ("-wal", "-shm", "-journal")),
            "SQLite sidecar is present")


@contextmanager
def read_legacy_file(stream, *, captured):
    stream.seek(0)
    header = stream.read(20)
    formats = (b"\x01\x01",) if captured else (b"\x01\x01", b"\x02\x02")
    require(header[:16] == b"SQLite format 3\0" and header[18:20] in formats,
            "unsupported or uncheckpointed SQLite format")
    parent = "/proc/self/fd" if sys.platform.startswith("linux") else "/dev/fd"
    path = Path(parent) / str(stream.fileno())
    db = sqlite3.connect(path.as_uri() + "?mode=ro&immutable=1", uri=True)
    try:
        db.create_collation("checklist_storage_v2", collation)
        configure_capture_read(db)
        yield db
    finally:
        db.close()


def compare_sqlite(source, capture):
    queries = {
        "schema": "SELECT type,name,tbl_name,sql FROM sqlite_schema ORDER BY name",
        "schema version": "PRAGMA user_version",
    }
    queries.update({name: f"SELECT rowid,* FROM {name} ORDER BY rowid" for name in sorted(CAPTURE_TABLES)})
    factories = source.text_factory, capture.text_factory
    source.text_factory = capture.text_factory = bytes
    try:
        for name, sql in queries.items():
            original, snapshot = source.execute(sql), capture.execute(sql)
            for left, right in zip_longest(original, snapshot):
                require(left == right and tuple(map(type, left)) == tuple(map(type, right)),
                        f"protected capture differs from preserved SQLite {name}")
    finally:
        source.text_factory, capture.text_factory = factories


@contextmanager
def open_capture(root, fence, approved):
    root = Path(root)
    fence = Path(fence)
    require(root not in fence.parents, "source fence must be out-of-store")
    with Directory(root) as capture, Directory(fence.parent) as parent:
        with parent.regular(fence.name) as marker_fd:
            fcntl.flock(marker_fd.fileno(), fcntl.LOCK_SH | fcntl.LOCK_NB)
            data = marker_fd.read(16385)
            require(len(data) <= 16384 and sha(data) == approved, "source fence digest differs")
            marker = decode(data)
            manifest, manifest_digest = capture.json("manifest.json", LIMITS["capture_manifest_bytes"])
            require(marker["format"] == "checklist-source-fence" and exact(marker["version"], 1)
                    and marker["source_manifest_sha256"] == manifest_digest, "source fence lineage differs")
            require(manifest["kind"] == "checklist-store-snapshot" and type(manifest["format"]) is int and manifest["format"] in (1, 2, 3)
                    and exact(time(manifest.get("capturedAt") or marker["captured_at"]), time(marker["captured_at"])),
                    "unsupported capture manifest")
            require(uuid_text(marker["fence_id"]) != str(UUID(int=0)), "empty source fence")
            yield Capture(root, manifest, manifest_digest, marker, approved)
            marker_fd.seek(0)
            require(sha(marker_fd.read(16385)) == approved, "source fence bytes changed")


def expanded_strings(items):
    previous = b""
    for prefix, suffix in items:
        require(type(prefix) is int and 0 <= prefix <= len(previous), "invalid inventory prefix")
        previous = previous[:prefix] + suffix.encode()
        yield previous.decode("utf-8")


def at(items, index):
    require(type(index) is int and 0 <= index < len(items), "invalid inventory index")
    return items[index]


def descriptors(manifest):
    values = manifest["objects"]
    if manifest["format"] == 1:
        yield from values
        return
    pool = list(expanded_strings(values["strings"]))
    for path, kind, expected, size, executable, link, content, *authorities in values["entries"]:
        actual, length = at(values["contents"], content)
        descriptor = {"relativePath": at(pool, path), "kind": at(pool, kind),
                      "executable": bool(executable),
                      "authorities": [at(pool, index) for index in authorities]}
        require(type(executable) is int and executable in (0, 1), "invalid executable flag")
        if expected != -1:
            descriptor["expectedSHA256"] = at(pool, expected)
        if link != -1:
            descriptor["linkTarget"] = at(pool, link)
        if size != -1:
            descriptor["expectedSize"] = size
        yield {"descriptor": descriptor, "sha256": at(pool, actual), "size": length}


def read_managed(root, manifest, prefix="managed/", *, missing_files=(), check_links=True, live_source=False):
    paths, links = {}, {}
    for entry in descriptors(manifest):
        descriptor = entry["descriptor"]
        loc = descriptor["relativePath"]
        kind = descriptor["kind"]
        require(type(descriptor["executable"]) is bool, "invalid managed executable flag")
        expected = entry["size"], entry["sha256"]
        require(loc not in paths and descriptor.get("expectedSHA256", expected[1]) == expected[1], "managed descriptor differs")
        if kind == "symlink":
            raw = root.link(prefix + loc)
            require(raw == descriptor["linkTarget"].encode() and exact((len(raw), sha(raw)), expected),
                    "managed link text differs")
            require(not descriptor["executable"], "captured link cannot be executable")
            links[loc] = descriptor["linkTarget"]
        else:
            require(kind == "file" and exact(descriptor.get("expectedSize", expected[0]), expected[0]), "managed file descriptor differs")
            with root.regular(prefix + loc) as stream:
                # Backup files have private storage permissions. The sealed
                # descriptor retains the original executable flag.
                if live_source:
                    executable = bool(os.fstat(stream.fileno()).st_mode & 0o111)
                    require(exact(executable, descriptor["executable"]), "managed executable mode differs")
                require(exact(digest_file(stream, expected[0]), expected), "file length or SHA-256 differs")
        paths[loc] = (loc, kind, descriptor["executable"], *expected, sorted(descriptor["authorities"]))
        pulse("managed-capture", "files", every=8192)
    if check_links:
        omitted = dict(missing_files)
        graph = links | {path: target for path, target in omitted.items() if target is not None}
        accounted = paths.keys() | omitted.keys()
        for name in graph:
            verify_link_scope(name, accounted, graph)
    return list(paths.values())


def verify_link_scope(name, paths, links):
    base = name.split("/")[:4]
    require(len(base) == 4 and base[0] == "source-captures" and base[3] == "source",
            "captured link has no source-capture root")
    visited = set()
    while name in links:
        require(name not in visited and len(visited) < 32, "captured link cycle or depth")
        visited.add(name)
        target = links[name]
        require(target and not target.startswith("/") and "\0" not in target and len(target.encode()) <= 4096,
                "unsafe captured link text")
        components = name.split("/")[:-1]
        for part in target.split("/"):
            if part == "..":
                require(len(components) > len(base), "captured link leaves source-capture root")
                components.pop()
            elif part not in {"", "."}:
                components.append(part)
        name = "/".join(components)
        require(name in paths, "captured link target has no inventory entry")


def inventory_absences(manifest):
    unavailable = manifest["unavailable"]
    if manifest["format"] == 3:
        reasons = unavailable["reasons"]
        entries = unavailable["entries"]
        authorities = expanded_strings((prefix, suffix) for _reason, prefix, suffix in entries)
        for item, authority in zip(entries, authorities, strict=True):
            yield authority, at(reasons, item[0])
    else:
        for item in unavailable:
            yield item["authority"], item["reason"]


def preserved_tree(config):
    with Directory(config["root"]) as root:
        name = config.get("database", "checklist.sqlite")
        check_sidecars(root, name)
        inventory = preserved_inventory(root, name)
        with root.regular(name) as db:
            mode = os.fstat(db.fileno()).st_mode
            proof = digest_file(db, os.fstat(db.fileno()).st_size)
        check_sidecars(root, name)
        return sha(canonical(sorted([*inventory, (name, mode, "file", *proof)])))


def preserved_inventory(root, database):
    result = []
    for relative, info, files in directory_entries(root.fd):
        result.append(("/".join(relative), info.st_mode, "directory"))
        for item in files:
            path = "/".join((*relative, item.name))
            if path != database:
                mode = item.stat(follow_symlinks=False).st_mode
                result.append((path, mode, *preserved_file(root, path, mode)))
                pulse("original-tree", "files", every=8192)
    return result


def preserved_file(root, path, mode):
    import stat

    if stat.S_ISLNK(mode):
        value = root.link(path)
        return "symlink", len(value), sha(value)
    require(stat.S_ISREG(mode), "preserved store contains a special file")
    with root.regular(path) as stream:
        return ("file", *digest_file(stream, os.fstat(stream.fileno()).st_size))
