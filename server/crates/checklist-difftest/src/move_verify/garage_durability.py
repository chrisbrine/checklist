"""Check and flush the single-node Garage deployment from its Linux host."""

import argparse
from contextlib import ExitStack, closing, contextmanager
import ctypes
import os
from pathlib import Path
import re
import stat
import subprocess
import sys
import tomllib

from evidence import (Directory, Refusal, canonical, decode, directory_entries, exact, file_id,
                      require, sha, unescape_mount_path)


SETTINGS = {"data_fsync": True, "metadata_fsync": True, "replication_factor": 1,
            "consistency_mode": "consistent", "db_engine": "sqlite"}
PATHS = {"metadata_dir": "/var/lib/garage/meta", "data_dir": "/var/lib/garage/data"}
HOST_STORAGE = Path("/srv/appdata/checklist/garage")
HOST_CONFIG = Path("/opt/fleet/stacks/checklist/garage.toml")
VERSION = r"dxflrs/garage:v2\.6\.0(?:@sha256:[a-f0-9]{64})?"
HASH = re.compile(r"[a-f0-9]{64}")


def storage_settings(config):
    settings = {name: config.get(name) for name in SETTINGS}
    settings["consistency_mode"] = config.get("consistency_mode", "consistent")
    require("replication_mode" not in config, "legacy Garage replication mode is unsupported")
    for name, expected in SETTINGS.items():
        require(exact(settings[name], expected), f"Garage durability setting differs: {name}")
    for name, path in PATHS.items():
        require(exact(config.get(name), path), f"Garage {name} differs from the rendered deployment")
    return settings | PATHS


def mounts(lines):
    for line in lines:
        front, back = line.split(b" - ", 1)
        mount, _, device, _, target, options, *_ = front.split()
        kind, _, super_options = back.split()
        yield (mount.decode(), device.decode(), Path(unescape_mount_path(target)), kind,
               set(options.split(b",")) | set(super_options.split(b",")))


def storage_mount(path, table, mount_id):
    matches = [(device, kind, flags) for mid, device, target, kind, flags in table
               if mid == mount_id and path.is_relative_to(target)]
    require(len(matches) == 1, "Garage write mount is unproved")
    device, kind, flags = matches[0]
    require(kind == b"ext4" and not flags & {b"ro", b"nobarrier", b"barrier=0"},
            "Garage write mount must be writable ext4 with barriers")
    require(not any(target != path and target.is_relative_to(path) for _, _, target, _, _ in table),
            "Garage write path contains another mount")
    return device


def docker(*args, data=None):
    environment = {name: value for name, value in os.environ.items() if name not in {"DOCKER_HOST", "DOCKER_CONTEXT"}}
    command = ["docker", "--host", "unix:///var/run/docker.sock", *args]
    return subprocess.run(command, env=environment, input=data, stdout=subprocess.PIPE,
                          stderr=subprocess.DEVNULL, check=True, timeout=30).stdout


def inspect(container):
    fields = ('{"id":{{json .Id}},"pid":{{.State.Pid}},"started":{{json .State.StartedAt}},'
              '"image":{{json .Config.Image}},"path":{{json .Path}},"args":{{json .Args}},'
              '"storageMounts":[{{range .Mounts}}'
              '{{if or (eq .Destination "/etc/garage.toml") (eq .Destination "/var/lib/garage")}}'
              '[{{json .Destination}},{{json .Source}},{{json .Type}},{{json .RW}}],{{end}}{{end}}null],'
              '"overrides":"{{range .Config.Env}}{{$name := index (split . "=") 0}}'
              '{{if or (eq $name "GARAGE_CONFIG_FILE") (eq $name "GARAGE_RPC_HOST")}}{{$name}} {{end}}{{end}}"}')
    current = decode(docker("inspect", "--type=container", "--format", fields, container))
    require(current["pid"] > 0 and re.fullmatch(VERSION, current["image"]) and not current["overrides"]
            and exact((current["path"], current["args"]), ("/garage", ["server"])),
            "unrecognized running Garage deployment")
    expected = [["/etc/garage.toml", str(HOST_CONFIG), "bind", False],
                ["/var/lib/garage", str(HOST_STORAGE), "bind", True]]
    require(exact(sorted(current["storageMounts"][:-1]), expected), "Garage binds differ from the rendered deployment")
    return current


def admin(container, action, args):
    return decode(docker("exec", "-i", container, "/garage", "json-api", action, "-", data=canonical(args)))


def require_bucket(container, bucket_id):
    local = docker("exec", container, "/garage", "node", "id", "-q").strip().split(b"@", 1)[0].decode("ascii")
    require(HASH.fullmatch(local), "Garage local node identity is unproved")
    status = admin(container, "GetClusterStatus", None)
    # RPC clients can appear in the peer list with no role in a storage layout.
    nodes = [node for node in status["nodes"] if node["role"] is not None or node["draining"]]
    require(len(nodes) == 1 and nodes[0]["isUp"] is True and nodes[0]["draining"] is False
            and exact(nodes[0]["id"], local) and ((nodes[0].get("role") or {}).get("capacity") or 0) > 0,
            "Garage requires one live local storage node")
    bucket = admin(container, "GetBucketInfo", {"id": bucket_id})
    require(exact(bucket["id"], bucket_id), "Garage write mount belongs to another bucket")
    return local


def load_config(proc):
    with (proc / "root/etc/garage.toml").open("rb") as stream:
        require(os.path.samestat(os.fstat(stream.fileno()), HOST_CONFIG.stat(follow_symlinks=False)),
                "Garage mounted configuration differs from its host file")
        raw = stream.read(65537)
    require(len(raw) <= 65536, "Garage configuration exceeds its bound")
    return storage_settings(tomllib.loads(raw.decode("utf-8"))), sha(raw)


def open_write_path(resources, root, path, table):
    fd = Directory.directory(path.parts[1:], root)
    resources.callback(os.close, fd)
    with open(f"/proc/self/fdinfo/{fd}", encoding="ascii") as descriptor:
        mount_id = next(line.split()[1] for line in descriptor if line.startswith("mnt_id:"))
    device = storage_mount(path, table, mount_id)
    info = os.fstat(fd)
    require(device == f"{os.major(info.st_dev)}:{os.minor(info.st_dev)}",
            "Garage directory differs from its write mount")
    require(os.path.samestat(info, (HOST_STORAGE / path.name).stat(follow_symlinks=False)),
            "Garage write path differs from its host directory")
    return fd, device, mount_id


def flush(fd):
    libc = ctypes.CDLL(None, use_errno=True)
    require(libc.syncfs(fd) == 0, "Garage filesystem sync failed")


def require_local_storage_files(fd):
    device = os.fstat(fd).st_dev
    with closing(directory_entries(fd)) as tree:
        for _, _, entries in tree:
            for entry in entries:
                info = entry.stat(follow_symlinks=False)
                require(stat.S_ISREG(info.st_mode) and info.st_dev == device,
                        "Garage write path contains a symlink, special file or other filesystem")


def require_open_sqlite(proc, metadata):
    files = [os.stat(name, dir_fd=metadata, follow_symlinks=False) for name in ("db.sqlite", "db.sqlite-wal")]
    require(all(stat.S_ISREG(info.st_mode) and info.st_dev == os.fstat(metadata).st_dev for info in files),
            "Garage SQLite database or WAL leaves the checked write path")
    pending = {file_id(info) for info in files}
    for handle in (proc / "fd").iterdir():
        try:
            pending.discard(file_id(handle.stat()))
        except FileNotFoundError:
            continue
    require(not pending, "Garage does not hold the checked SQLite database and WAL open")


@contextmanager
def open_storage(current):
    proc = Path("/proc") / str(current["pid"])
    settings, config_sha = load_config(proc)
    with (proc / "mountinfo").open("rb") as lines:
        table = list(mounts(lines))
    with ExitStack() as resources:
        root = os.open(proc / "root", os.O_RDONLY | os.O_DIRECTORY)
        resources.callback(os.close, root)
        paths = [open_write_path(resources, root, Path(path), table) for path in PATHS.values()]
        ids = [file_id(os.fstat(fd)) for fd, _, _ in paths]
        require(len(set(ids)) == len(PATHS), "Garage write paths have the same identity")
        require_open_sqlite(proc, paths[0][0])
        yield {"settings": settings, "config_sha256": config_sha, "directories": [list(key) for key in ids]}, paths


def check_receipt(proof, attempt, bucket_id, phase):
    require(exact((proof.get("attempt"), proof.get("bucket_id"), proof.get("phase")), (attempt, bucket_id, phase)),
            "Garage durability receipt is for another move or phase")
    deployment = proof["storage"]
    settings = storage_settings(deployment["settings"])
    directories = deployment["directories"]
    require(exact(settings, deployment["settings"]) and proof.get("synced") is True
            and len(directories) == 2 and not exact(*directories)
            and all(len(entry) == 2 and all(type(value) is int and value > 0 for value in entry) for entry in directories)
            and all(type(deployment.get(name)) is str and HASH.fullmatch(deployment[name])
                    for name in ("node", "container", "config_sha256"))
            and type(deployment["started"]) is str and deployment["started"],
            "Garage write paths were not synced")
    return deployment


def verify_sync(container, current, attempt, bucket, phase, storage, descriptors):
    for fd in descriptors.values():
        flush(fd)
    require(exact(inspect(container), current), "Garage deployment changed during sync")
    proof = {"attempt": attempt, "bucket_id": bucket, "phase": phase, "storage": storage, "synced": True}
    print(canonical(proof).decode(), flush=True)


def serve(container, attempt, bucket):
    current = inspect(container)
    node = require_bucket(current["id"], bucket)
    with open_storage(current) as (storage, paths):
        for fd, _, _ in paths:
            require_local_storage_files(fd)
        descriptors = {device: fd for fd, device, _ in paths}
        deployment = storage | {"node": node, "container": current["id"], "started": current["started"]}
        verify_sync(container, current, attempt, bucket, "preflight", deployment, descriptors)
        request = sys.stdin.buffer.readline(64)
        if not request:
            return
        require(request == b"before_promotion\n" and exact(inspect(container), current)
                and require_bucket(current["id"], bucket) == node, "Garage changed after preflight")
        with open_storage(current) as (checked, checked_paths):
            require(exact(checked, storage) and [entry[2] for entry in checked_paths] == [entry[2] for entry in paths],
                    "Garage write paths changed after preflight")
        verify_sync(container, current, attempt, bucket, "before_promotion", deployment, descriptors)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--container", required=True)
    args = parser.parse_args()
    try:
        require(sys.platform == "linux" and tuple(map(int, os.uname().release.split(".")[:2])) >= (5, 8),
                "Garage write sync requires Linux 5.8 or later")
        serve(args.container, os.environ["MOVE_VERIFY_ATTEMPT"], os.environ["MOVE_VERIFY_GARAGE_BUCKET_ID"])
        return 0
    except Exception as error:
        print(str(error) if isinstance(error, Refusal) else type(error).__name__, file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
