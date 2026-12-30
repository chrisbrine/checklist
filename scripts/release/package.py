"""Package a complete staged nightly from one reviewed commit."""
import argparse
from pathlib import Path

from bundles import build
from manifest import LIFETIME, PROVIDERS, TIME_FORMAT, integer, now, timestamp, write_release
from receipts import check_receipt, mac_evidence
from signatures import decode, read_key, require, signing_options


def release_options(parser):
    signing_options(parser)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--pins", required=True, type=Path)
    parser.add_argument("--current-sequence", type=int, required=True)
    parser.add_argument("--published-at", type=timestamp)


def metadata(args, stream, version):
    integer(args.current_sequence, 0)
    seq = args.current_sequence + 1
    published = args.published_at or now()
    return dict(schema_version=1, stream=stream, sequence=seq, providers=PROVIDERS,
                version=f"{version}-{stream}.{published:%Y%m%d}.{seq}",
                published_at=published.strftime(TIME_FORMAT), signing_key_id=args.signing_key_id,
                expires_at=(published + LIFETIME).strftime(TIME_FORMAT))


def finish(args, doc):
    return write_release(args.output, doc, read_key(args.signing_key_file),
                         decode(args.pins.read_bytes()), args.current_sequence)


def package(args):
    stage = args.staging_dir
    require(not stage.is_symlink(), "invalid stage")
    check_receipt(stage / "mac.json", mac_evidence(stage, args.commit_sha),
                  decode(args.mac_pins.read_bytes()))
    doc = metadata(args, "nightly", args.base_version)
    args.output.mkdir(parents=True)
    doc.update(commit_sha=args.commit_sha, min_server_schema_migration=args.migration,
               artifacts=build(stage, args.output))
    return finish(args, doc)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    release_options(parser)
    parser.add_argument("--staging-dir", type=Path, required=True)
    parser.add_argument("--mac-pins", type=Path, required=True)
    parser.add_argument("--commit-sha", required=True)
    parser.add_argument("--migration", required=True)
    parser.add_argument("--base-version", required=True)
    package(parser.parse_args())
