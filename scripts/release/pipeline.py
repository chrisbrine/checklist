"""Run on a protected, serialized Linux publisher with trusted native inputs."""
import argparse
import fcntl
import os
import subprocess
import tempfile
from pathlib import Path

from forge import primary, retry
from manifest import STREAMS, channel, verify_directory
from package import package
from promote import promote
from publish import check_nightly_tag, fetch_nightly, previous, publish
from signatures import canonical, decode, matches, require
from stage import REPO, import_native, stage_linux


def route(stream, nightly_tag):
    channel(stream)
    if stream == "testing":
        check_nightly_tag(nightly_tag)
    else:
        require(not nightly_tag, "nightly does not accept a source tag")


def prepare(args, home, scratch):
    args.pins = home / "release-keys.json"
    args.mac_pins = home / "mac-keys.json"
    args.qualification_pins = home / "qualification-keys.json"
    args.directory = scratch / "source"
    args.output = scratch / "signed"
    args.signing_key_file = args.published_at = None
    args.signing_key_id = (home / "active-key-id").read_text().strip()
    if args.stream == "testing":
        args.receipt = home / "qualified" / (args.nightly_tag + ".json")
        return
    args.staging_dir = scratch / "stage"
    args.base_version = (REPO / "VERSION").read_text().strip()
    migrations = REPO / "server/crates/checklist-store-core/migrations"
    args.migration = max(path.name[:6] for path in migrations.glob("[0-9]*.sql"))
    import_native(home / "native" / args.commit_sha, args.staging_dir)
    stage_linux(args.staging_dir)


def secret(name):
    value = subprocess.check_output(["secrets", "get", name], stderr=subprocess.DEVNULL).decode().strip()
    require(bool(value), "missing release credential")
    os.environ[name] = value


def assemble(args, home, scratch, pending):
    prepare(args, home, scratch)
    pins = decode(args.pins.read_bytes())
    secret("GITEA_TOKEN")
    forge = primary()
    head = retry(lambda: forge.lookup("channel-" + args.stream))
    args.current_sequence = previous(head)["sequence"] if head else 0
    floor = home / (args.stream + ".sequence")
    if floor.exists():
        require(args.current_sequence >= int(floor.read_text()), "primary sequence regressed")
    if args.stream == "testing":
        args.current_source_sequence = previous(head)["source_sequence"] if head else 0
        fetch_nightly(forge, args.nightly_tag, args.directory, pins)
    secret("CHECKLIST_RELEASE_SIGNING_KEY_B64")
    try:
        if args.stream == "testing":
            promote(args)
        else:
            package(args)
    finally:
        os.environ.pop("CHECKLIST_RELEASE_SIGNING_KEY_B64")
    verify_directory(args.output, pins, args.stream, args.current_sequence)
    state = dict(current=args.current_sequence, nightly_tag=args.nightly_tag)
    (args.output / "request.json").write_bytes(canonical(state))
    args.output.rename(pending)


def run(args, home, scratch):
    pending = home / ("pending-" + args.stream)
    if pending.exists():
        secret("GITEA_TOKEN")
    else:
        assemble(args, home, scratch, pending)
    request = decode((pending / "request.json").read_bytes())
    require(request["nightly_tag"] == args.nightly_tag, "finish pending promotion first")
    pins = decode((home / "release-keys.json").read_bytes())
    secret("GITHUB_RELEASE_TOKEN")
    result = publish(pending, pins, args.stream, request["current"])
    floor = scratch / "sequence"
    floor.write_text(str(request["current"] + 1))
    floor.replace(home / (args.stream + ".sequence"))
    pending.rename(scratch / "published")
    print("Verified on Gitea and GitHub Releases", result)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--stream", choices=STREAMS, required=True)
    parser.add_argument("--nightly-tag", default="")
    parser.add_argument("--commit-sha", required=True)
    args = parser.parse_args()
    route(args.stream, args.nightly_tag)
    matches(args.commit_sha, "[0-9a-f]{40}")
    head = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=REPO, text=True).strip()
    require(args.commit_sha == head, "checkout differs from workflow commit")
    os.environ["CHECKLIST_BUILD_COMMIT"] = head
    home = Path(os.environ["CHECKLIST_RELEASE_HOME"])
    with (home / "publisher.lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        run(args, home, Path(tempfile.mkdtemp()))


if __name__ == "__main__":
    main()
