"""Closed Checklist channel v1 format and offline verification."""
import argparse
import hashlib
from datetime import datetime, timedelta, timezone
from pathlib import Path

from signatures import (authenticate, canonical, decode, fields, key_name, matches, require,
                        sign_document)

STREAMS = ("nightly", "testing")
DARWIN = "darwin-universal"
WINDOWS = "windows-amd64"
LINUX = "linux-amd64"
STATIC = "linux-amd64-musl"
CLIENTS = (STATIC, DARWIN, WINDOWS)
TARGETS = {"server-bundle": (LINUX,), "web-bundle": ("any",), "cli": CLIENTS,
           "relay": CLIENTS, "desktop": (LINUX, DARWIN, WINDOWS)}
PROVIDERS = [
    {"id": "gitea", "base_url": "https://git.nalgrove.home.arpa/chris/checklist/releases/download"},
    {"id": "github", "base_url": "https://github.com/chrisbrine/checklist/releases/download"},
]
TIME_FORMAT = "%Y-%m-%dT%H:%M:%SZ"
LIFETIME = timedelta(days=30)
TOP = ("schema_version stream version sequence commit_sha published_at expires_at "
       "min_server_schema_migration signing_key_id providers artifacts").split()
NUMBER = r"(?:0|[1-9][0-9]{0,8})"


def now():
    return datetime.now(timezone.utc).replace(microsecond=0)


def timestamp(value):
    matches(value, r"[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}Z")
    return datetime.strptime(value, TIME_FORMAT).replace(tzinfo=timezone.utc)


def channel(stream):
    require(stream in STREAMS, "unsupported release stream")
    return f"channel-{stream}.json"


def tag(doc):
    return f'{doc["stream"]}-{doc["version"]}'


def filename(component, platform):
    suffix = "zip" if platform == WINDOWS else "tar.gz"
    return f"{component}-{platform}.{suffix}"


def records(doc):
    for platforms in doc["artifacts"].values():
        yield from platforms.values()


def integer(value, minimum=1):
    require(type(value) is int and minimum <= value <= 2**63 - 1, "invalid integer")


def check_artifacts(artifacts):
    fields(artifacts, TARGETS)
    for component, targets in TARGETS.items():
        fields(artifacts[component], targets)
        for platform in targets:
            item = artifacts[component][platform]
            fields(item, ("filename", "size_bytes", "sha256"))
            require(item["filename"] == filename(component, platform), "invalid asset name")
            integer(item["size_bytes"])
            matches(item["sha256"], "[0-9a-f]{64}")


def validate(doc, stream, current, at=None):
    channel(stream)
    fields(doc, TOP)
    integer(doc["schema_version"])
    require(doc["schema_version"] == 1 and doc["stream"] == stream, "wrong schema or stream")
    integer(current, 0)
    integer(doc["sequence"])
    require(doc["sequence"] > current, "sequence did not advance")
    published, expires = timestamp(doc["published_at"]), timestamp(doc["expires_at"])
    at = at or now()
    require(published <= at < expires <= published + LIFETIME, "invalid release lifetime")
    prefix = rf"{NUMBER}\.{NUMBER}\.{NUMBER}-{stream}\.{published:%Y%m%d}\."
    matches(doc["version"], prefix + str(doc["sequence"]))
    matches(doc["commit_sha"], "[0-9a-f]{40}")
    matches(doc["min_server_schema_migration"], "[0-9]{6}")
    key_name(doc["signing_key_id"])
    require(doc["providers"] == PROVIDERS, "invalid provider order or URLs")
    check_artifacts(doc["artifacts"])
    return doc


def sign(doc, pem, at=None):
    validate(doc, doc["stream"], 0, at)
    return sign_document(doc, pem)


def verify(payload, detached, pins, stream, current, at=None):
    return validate(authenticate(payload, detached, pins), stream, current, at)


def describe(path):
    require(path.is_file() and not path.is_symlink(), "expected regular asset")
    with path.open("rb") as data:
        digest = hashlib.file_digest(data, "sha256").hexdigest()
    return dict(filename=path.name, sha256=digest, size_bytes=path.stat().st_size)


def sums(doc):
    return "".join(sorted(f'{row["sha256"]}  {row["filename"]}\n'
                          for row in records(doc))).encode()


def verify_directory(root, pins, stream, current, at=None):
    name = channel(stream)
    doc = verify((root / name).read_bytes(), (root / (name + ".sig")).read_bytes(),
                 pins, stream, current, at)
    require((root / "SHA256SUMS").read_bytes() == sums(doc), "incorrect checksum list")
    for row in records(doc):
        require(describe(root / row["filename"]) == row, "incorrect asset digest or length")
    return doc


def write_release(root, doc, pem, pins, current):
    name = channel(doc["stream"])
    signature = sign(doc, pem)
    verify(canonical(doc), signature, pins, doc["stream"], current)
    for filename_, data in [(name, canonical(doc)), (name + ".sig", signature),
                            ("SHA256SUMS", sums(doc))]:
        (root / filename_).write_bytes(data)
    return verify_directory(root, pins, doc["stream"], current)


def verification_options(parser):
    parser.add_argument("--directory", type=Path, required=True)
    parser.add_argument("--pins", type=Path, required=True)
    parser.add_argument("--stream", choices=STREAMS, required=True)
    parser.add_argument("--current-sequence", type=int, required=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    verification_options(parser)
    args = parser.parse_args()
    verified = verify_directory(args.directory, decode(args.pins.read_bytes()),
                                args.stream, args.current_sequence)
    print(tag(verified))
