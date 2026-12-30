"""Promote qualified nightly bytes to the next testing sequence."""
import argparse
import shutil
from pathlib import Path

from manifest import records, tag, verify_directory
from package import finish, metadata, release_options
from receipts import check_receipt, qualification
from signatures import decode, require


def promote(args):
    doc = verify_directory(args.directory, decode(args.pins.read_bytes()), "nightly", 0)
    require(tag(doc) == args.nightly_tag, "nightly tag mismatch")
    check_receipt(args.receipt, qualification(doc), decode(args.qualification_pins.read_bytes()))
    args.output.mkdir(parents=True)
    for item in records(doc):
        name = item["filename"]
        shutil.copyfile(args.directory / name, args.output / name)
    doc.update(metadata(args, "testing", doc["version"].split("-")[0]))
    return finish(args, doc)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    release_options(parser)
    parser.add_argument("--directory", required=True, type=Path)
    parser.add_argument("--nightly-tag", required=True)
    parser.add_argument("--receipt", required=True, type=Path)
    parser.add_argument("--qualification-pins", required=True, type=Path)
    promote(parser.parse_args())
