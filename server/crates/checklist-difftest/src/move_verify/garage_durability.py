"""Check and flush the single-node Garage deployment from its Linux host."""

import argparse
from contextlib import ExitStack, closing, contextmanager
import ctypes
import os
from pathlib import Path
import re
import select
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
COMPOSE = HOST_CONFIG.with_name("compose.yml")
FLEET_ENV = HOST_CONFIG.parents[2] / "config/fleet.env"
CONTAINER = "checklist-garage-1"
VERSION = r"dxflrs/garage:v2\.6\.0(?:@sha256:[a-f0-9]{64})?"
HASH = re.compile(r"[a-f0-9]{64}")
PHASES = (b"after_probe\n", b"before_readback\n", b"after_readback\n", b"before_promotion\n")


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


def docker(*args, data=None, timeout=30, fleet=False, merge_stderr=False):
    environment = {name: value for name, value in os.environ.items()
                   if not name.startswith(("DOCKER_", "COMPOSE_"))}
    if fleet:
        environment |= {"APPDATA": str(HOST_STORAGE.parents[1]),
                        "SECRETS_DIR": str(HOST_STORAGE.parents[1] / ".secrets")}
    command = ["docker", "--host", "unix:///var/run/docker.sock", *args]
    stderr = subprocess.STDOUT if merge_stderr else subprocess.DEVNULL
    return subprocess.run(command, env=environment, input=data, stdout=subprocess.PIPE,
                          stderr=stderr, check=True, timeout=timeout).stdout


def inspect(container):
    fields = ('{"id":{{json .Id}},"pid":{{.State.Pid}},"imageId":{{json .Image}},"name":{{json .Name}},'
              '"image":{{json .Config.Image}},"path":{{json .Path}},"args":{{json .Args}},'
              '"project":{{json (index .Config.Labels "com.docker.compose.project")}},'
              '"service":{{json (index .Config.Labels "com.docker.compose.service")}},'
              '"configFiles":{{json (index .Config.Labels "com.docker.compose.project.config_files")}},'
              '"storageMounts":[{{range .Mounts}}'
              '{{if or (eq .Destination "/etc/garage.toml") (eq .Destination "/var/lib/garage")}}'
              '[{{json .Destination}},{{json .Source}},{{json .Type}},{{json .RW}}],{{end}}{{end}}null],'
              '"overrides":"{{range .Config.Env}}{{$name := index (split . "=") 0}}'
              '{{if or (eq $name "GARAGE_CONFIG_FILE") (eq $name "GARAGE_RPC_HOST")}}{{$name}} {{end}}{{end}}"}')
    current = decode(docker("inspect", "--type=container", "--format", fields, container))
    require(current["pid"] > 0 and re.fullmatch(VERSION, current["image"]) and not current["overrides"]
            and exact((current["path"], current["args"]), ("/garage", ["server"])),
            "unrecognized running Garage deployment")
    require(exact([current["project"], current["service"], current["configFiles"], current["name"]],
                  ["checklist", "garage", str(COMPOSE), "/" + CONTAINER]),
            "Garage is outside the rendered Compose service")
    expected = [["/etc/garage.toml", str(HOST_CONFIG), "bind", False],
                ["/var/lib/garage", str(HOST_STORAGE), "bind", True]]
    require(exact(sorted(current["storageMounts"][:-1]), expected), "Garage binds differ from the rendered deployment")
    return current


def process_generation(pid):
    # Linux stat field 22 is measured from boot. The command name may contain spaces or parentheses.
    tail = (Path("/proc") / str(pid) / "stat").read_bytes().rsplit(b") ", 1)[1].split()
    return [pid, int(tail[19])]


def recreate(container):
    original = inspect(container)
    previous = process_generation(original["pid"])
    with open_storage(original, require_handles=False) as (checked, _):
        docker("compose", "--env-file", str(FLEET_ENV), "-p", "checklist",
               "--project-directory", str(COMPOSE.parent), "-f", str(COMPOSE), "up", "-d",
               "--no-deps", "--no-build", "--pull", "never", "--force-recreate",
               "--wait", "--wait-timeout", "75", "garage", timeout=100, fleet=True)
    current = inspect(CONTAINER)
    generation = process_generation(current["pid"])
    require(current["id"] != original["id"] and generation != previous
            and current["imageId"] == original["imageId"],
            "Garage recreation did not replace the checked container and process")
    return current, generation, checked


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


def load_config(proc, host_config=None):
    if host_config is None:
        host_config = HOST_CONFIG
    with (proc / "root/etc/garage.toml").open("rb") as stream:
        require(os.path.samestat(os.fstat(stream.fileno()), host_config.stat(follow_symlinks=False)),
                "Garage mounted configuration differs from its host file")
        raw = stream.read(65537)
    require(len(raw) <= 65536, "Garage configuration exceeds its bound")
    return storage_settings(tomllib.loads(raw.decode("utf-8"))), sha(raw)


def open_write_path(resources, root, path, table, host_storage):
    fd = Directory.directory(path.parts[1:], root)
    resources.callback(os.close, fd)
    with open(f"/proc/self/fdinfo/{fd}", encoding="ascii") as descriptor:
        mount_id = next(line.split()[1] for line in descriptor if line.startswith("mnt_id:"))
    device = storage_mount(path, table, mount_id)
    info = os.fstat(fd)
    require(device == f"{os.major(info.st_dev)}:{os.minor(info.st_dev)}",
            "Garage directory differs from its write mount")
    require(os.path.samestat(info, (host_storage / path.name).stat(follow_symlinks=False)),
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


def open_storage(current, *, require_handles=True):
    return open_storage_paths(current, HOST_CONFIG, HOST_STORAGE, require_handles=require_handles)


@contextmanager
def open_storage_paths(current, host_config, host_storage, *, require_handles=True):
    proc = Path("/proc") / str(current["pid"])
    settings, config_sha = load_config(proc, host_config)
    with (proc / "mountinfo").open("rb") as lines:
        table = list(mounts(lines))
    with ExitStack() as resources:
        root = os.open(proc / "root", os.O_RDONLY | os.O_DIRECTORY)
        resources.callback(os.close, root)
        paths = [open_write_path(resources, root, Path(path), table, host_storage) for path in PATHS.values()]
        ids = [file_id(os.fstat(fd)) for fd, _, _ in paths]
        require(len(set(ids)) == len(PATHS), "Garage write paths have the same identity")
        if require_handles:
            require_open_sqlite(proc, paths[0][0])
        yield {"settings": settings, "config_sha256": config_sha, "directories": [list(key) for key in ids]}, paths


def check_receipt(proof, attempt, bucket_id, phase):
    require(exact((proof.get("attempt"), proof.get("bucket_id"), proof.get("phase")), (attempt, bucket_id, phase)),
            "Garage durability receipt is for another move or phase")
    deployment = proof["storage"]
    settings = storage_settings(deployment["settings"])
    directories = deployment["directories"]
    process = deployment.get("process")
    require(exact(settings, deployment["settings"])
            and proof.get("synced") is (phase in {"preflight", "before_promotion"})
            and len(directories) == 2 and not exact(*directories)
            and all(len(entry) == 2 and all(type(value) is int and value > 0 for value in entry) for entry in directories)
            and all(type(deployment.get(name)) is str and HASH.fullmatch(deployment[name])
                    for name in ("node", "container", "config_sha256"))
            and isinstance(process, list) and len(process) == 2
            and all(type(value) is int and value > 0 for value in process),
            "Garage write paths were not synced")
    return deployment


def emit(check, attempt, bucket, phase, storage, descriptors, reply=None):
    check()
    for fd in descriptors.values():
        flush(fd)
    if descriptors:
        check()
    proof = {"attempt": attempt, "bucket_id": bucket, "phase": phase, "storage": storage,
             "synced": bool(descriptors)}
    print(canonical(proof).decode(), file=reply, flush=True)


def serve(container, attempt, bucket):
    current, generation, checked = recreate(container)
    with ExitStack() as resources:
        pidfd = os.pidfd_open(current["pid"])
        resources.callback(os.close, pidfd)
        poll = select.poll()
        poll.register(pidfd, select.POLLIN)

        def check():
            require(exact(inspect(CONTAINER), current) and process_generation(current["pid"]) == generation
                    and not poll.poll(0), "Garage container or process changed after recreation")

        check()
        storage, paths = resources.enter_context(open_storage(current))
        require(exact(storage, checked), "Garage write configuration changed at recreation")
        node = require_bucket(current["id"], bucket)
        for fd, _, _ in paths:
            require_local_storage_files(fd)
        deployment = storage | {"node": node, "container": current["id"], "process": generation}
        serve_receipts(check, attempt, bucket, deployment, paths, current=current)


def serve_receipts(check, attempt, bucket, deployment, paths, *, current,
                   open_current=None, request=None, reply=None):
    request = sys.stdin.buffer if request is None else request
    descriptors = {device: fd for fd, device, _ in paths}
    emit(check, attempt, bucket, "preflight", deployment, descriptors, reply)
    for expected in PHASES:
        phase = expected.strip().decode("ascii")
        message = request.readline(64)
        require(message, f"Garage durability caller closed before {phase}")
        require(message == expected, f"unexpected Garage durability request for {phase}")
        if phase == "before_promotion":
            check()
            check_paths(deployment, paths, current, bucket, open_current)
            emit(check, attempt, bucket, phase, deployment, descriptors, reply)
        else:
            emit(check, attempt, bucket, phase, deployment, {}, reply)


def check_paths(deployment, paths, current, bucket, open_current=None):
    require(require_bucket(current["id"], bucket) == deployment["node"], "Garage storage node changed")
    with (open_storage if open_current is None else open_current)(current) as (checked, checked_paths):
        require(exact(checked, {name: deployment[name] for name in checked})
                and [entry[2] for entry in checked_paths] == [entry[2] for entry in paths],
                "Garage write paths changed after preflight")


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
