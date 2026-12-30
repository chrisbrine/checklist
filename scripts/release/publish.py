"""Publish exact verified assets, version first, rolling manifest last."""
import argparse
import hashlib
import io
import json

from forge import providers, retry
from manifest import (canonical, channel, describe, integer, records, tag, verification_options,
                      verify, verify_directory)
from signatures import authenticate, decode, fields, matches, require


def asset_map(release):
    result = {asset["name"]: asset for asset in release["assets"]}
    require(len(result) == len(release["assets"]), "ambiguous release assets")
    return result


def marker(root, doc, pins):
    digest = hashlib.sha256(canonical(doc)).hexdigest()
    info = dict(sequence=doc["sequence"], version=doc["version"], manifest_sha256=digest)
    if doc["stream"] == "testing":
        proof = authenticate((root / "promotion.json").read_bytes(),
                             (root / "promotion.json.sig").read_bytes(), pins)
        fields(proof, ("kind", "signing_key_id", "manifest_sha256", "source_sequence"))
        require(proof["kind"] == "promotion-v1" and proof["manifest_sha256"] == digest
                and proof["signing_key_id"] == doc["signing_key_id"], "wrong promotion proof")
        integer(proof["source_sequence"])
        info["source_sequence"] = proof["source_sequence"]
    return info


def previous(release):
    body = json.loads(release["body"])
    integer(body["sequence"])
    if release["tag_name"] == "channel-testing":
        integer(body.get("source_sequence"))
    matches(body["manifest_sha256"], "[a-f0-9]{64}")
    return body


def version_key(version):
    base, suffix = version.split("-")
    _, date, sequence = suffix.split(".")
    return tuple(map(int, [*base.split("."), date, sequence]))


def check_advance(release, new):
    old = previous(release)
    if old != new:
        if "source_sequence" in new:
            require(old["source_sequence"] < new["source_sequence"], "nightly source rollback")
        require(old["sequence"] < new["sequence"]
                and version_key(old["version"]) < version_key(new["version"]),
                "release conflict or rollback")


def reserve(forge, doc, rolling, new):
    release_tag = "channel-" + doc["stream"] if rolling else tag(doc)
    release = forge.lookup(release_tag)
    body = canonical(new).decode().strip()
    if release is None:
        payload = dict(tag_name=release_tag, name=release_tag, target_commitish=doc["commit_sha"],
                       prerelease=True, body=body)
        release = forge.api_call("", payload, "POST")
    elif previous(release) != new:
        require(rolling, "immutable release conflict")
        check_advance(release, new)
        release = forge.api_call("/" + str(release["id"]), {"body": body}, "PATCH")
    require(release["tag_name"] == release_tag and previous(release) == new, "reservation failed")
    integer(release["id"])
    return release


def sync(forge, release, path, rolling):
    asset = asset_map(release).get(path.name)
    row = describe(path)
    expected = row["size_bytes"], row["sha256"]
    if asset is not None:
        same_length = asset["size"] == expected[0]
        if same_length and forge.download(release, asset, expected[0]) == expected:
            return
        # Only replace rolling replicas or failed GitHub starter uploads.
        require(rolling or asset.get("state") == "starter", "immutable asset differs")
        forge.api_call(forge.asset_path(release, asset), method="DELETE")
    uploaded = forge.upload(release, path)
    require(uploaded["name"] == path.name, "asset renamed")
    require(forge.download(release, uploaded, expected[0]) == expected, "upload readback failed")


def publish_release(forge, root, doc, rolling, new):
    release = reserve(forge, doc, rolling, new)
    name = channel(doc["stream"])
    for row in records(doc):
        sync(forge, release, root / row["filename"], rolling)
    for metadata in ("SHA256SUMS", name + ".sig", name):
        sync(forge, release, root / metadata, rolling)


def publish(root, pins, stream, current, destinations=None, dry_run=False):
    doc = verify_directory(root, pins, stream, current)
    new = marker(root, doc, pins)
    if dry_run:
        return tag(doc)
    for forge in destinations or providers():
        head = retry(lambda: forge.lookup("channel-" + stream))
        if head:
            check_advance(head, new)
        for rolling in (False, True):
            retry(lambda: publish_release(forge, root, doc, rolling, new))
    return tag(doc)


def check_nightly_tag(release_tag):
    matches(release_tag, r"nightly-[0-9.]+-nightly\.[0-9]{8}\.[1-9][0-9]*")


def fetch_nightly(forge, release_tag, root, pins):
    check_nightly_tag(release_tag)
    release = retry(lambda: forge.lookup(release_tag))
    require(release is not None, "nightly not found")
    assets = asset_map(release)

    def fetch(name, limit=65536):
        with io.BytesIO() as data:
            forge.download(release, assets[name], limit, data)
            return data.getvalue()

    name = channel("nightly")
    payload = retry(lambda: fetch(name))
    detached = retry(lambda: fetch(name + ".sig"))
    doc = verify(payload, detached, pins, "nightly", 0)
    require(tag(doc) == release_tag, "unexpected nightly")
    root.mkdir(parents=True)
    (root / name).write_bytes(payload)
    (root / (name + ".sig")).write_bytes(detached)
    (root / "SHA256SUMS").write_bytes(retry(lambda: fetch("SHA256SUMS")))
    for item in records(doc):
        def download(row=item):
            with (root / row["filename"]).open("wb") as target:
                forge.download(release, assets[row["filename"]], row["size_bytes"], target)
        retry(download)
    return verify_directory(root, pins, "nightly", 0)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    verification_options(parser)
    parser.add_argument("--dry-run", action="store_true")
    args = parser.parse_args()
    print(publish(args.directory, decode(args.pins.read_bytes()), args.stream,
                  args.current_sequence, dry_run=args.dry_run))
