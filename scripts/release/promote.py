"""Promote qualified nightly bytes to the next testing sequence."""
import argparse
import shutil
from pathlib import Path

from manifest import describe, channel, integer, records, tag, verify_directory
from package import finish, metadata, release_options
from receipts import attest, check_receipt, qualification
from signatures import decode, read_key, require


def promote(args):
    floor = getattr(args, "current_source_sequence", 0)
    integer(floor, 0)
    doc = verify_directory(args.directory, decode(args.pins.read_bytes()), "nightly", floor)
    require(tag(doc) == args.nightly_tag, "nightly tag mismatch")
    check_receipt(args.receipt, qualification(doc), decode(args.qualification_pins.read_bytes()))
    args.output.mkdir(parents=True)
    for item in records(doc):
        name = item["filename"]
        shutil.copyfile(args.directory / name, args.output / name)
    source_sequence = doc["sequence"]
    doc.update(metadata(args, "testing", doc["version"].split("-")[0]))
    testing = finish(args, doc)
    digest = describe(args.output / channel("testing"))["sha256"]
    evidence = dict(kind="promotion-v1", source_sequence=source_sequence, manifest_sha256=digest)
    attest(args.output / "promotion.json", evidence, args.signing_key_id, read_key(args.signing_key_file))
    return testing


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    release_options(parser)
    parser.add_argument("--directory", required=True, type=Path)
    parser.add_argument("--nightly-tag", required=True)
    parser.add_argument("--current-source-sequence", type=int, default=0)
    parser.add_argument("--receipt", required=True, type=Path)
    parser.add_argument("--qualification-pins", required=True, type=Path)
    promote(parser.parse_args())
