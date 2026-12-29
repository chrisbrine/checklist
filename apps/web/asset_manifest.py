"""Package the shared frontend and verify a staged release, including every on-disk byte."""

import argparse
import hashlib
import json
import os
import re
import shutil
import stat
import tempfile
from pathlib import Path

from bundle_web import bundle_assets

MANIFEST = "asset-manifest.json"
BINDINGS = {"checklist_web_core.js", "checklist_web_core_bg.wasm"}
REQUIRED = BINDINGS | {"index.html", "style.css", "manifest.webmanifest", "main.js"}
SPECIAL = {"index.html": "text/html; charset=utf-8",
           "manifest.webmanifest": "application/manifest+json; charset=utf-8"}
TYPES = {".js": "text/javascript; charset=utf-8", ".css": "text/css; charset=utf-8", ".wasm": "application/wasm"}
MAX_BYTES = 32 * 1024 * 1024
HEX64_RE = re.compile(r"[0-9a-f]{64}")


def media_type(name):
    if name in SPECIAL:
        return SPECIAL[name]
    if ".." in name or not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]{0,127}", name) or Path(name).suffix not in TYPES:
        raise ValueError(f"invalid asset name: {name!r}")
    return TYPES[Path(name).suffix]


def regular_bytes(path, limit=MAX_BYTES):
    def open_regular(name, flags):
        return os.open(name, flags | os.O_NOFOLLOW | os.O_NONBLOCK)

    with open(path, "rb", opener=open_regular) as source:
        info = os.fstat(source.fileno())
        if not stat.S_ISREG(info.st_mode) or info.st_size > limit:
            raise ValueError(f"invalid release file: {path.name}")
        contents = source.read(limit + 1)
        if len(contents) != info.st_size:
            raise ValueError(f"release file changed: {path.name}")
        return contents


def inventory(folder):
    if folder.is_symlink() or not folder.is_dir():
        raise ValueError("invalid release directory")
    names = {path.name for path in folder.iterdir()} - {MANIFEST}
    needs_player = "take-canvas.js" in names or "media-chunk.js" in names
    required = REQUIRED | ({"webcodecs-player.js"} if needs_player else set())
    if not required <= names or len(names) > 256:
        raise ValueError(f"invalid release inventory ({len(names)} files), missing {sorted(required - names)}")
    files = []
    for name in sorted(names):
        mime = media_type(name)
        data = regular_bytes(folder / name)
        files.append(dict(path=name, media_type=mime, bytes=len(data), sha256=hashlib.sha256(data).hexdigest()))
    return {"schema_version": 1, "files": files}


def unique_object(pairs):
    obj = dict(pairs)
    if len(obj) != len(pairs):
        raise ValueError("duplicate manifest key")
    return obj


# The shared take player stands beside the Rust code that it belongs to.
SHARED = ("../../server/crates/checklist-web-core/js/webcodecs-player.js",)


def runtime_files(source):
    for file in source.iterdir():
        if file.suffix in {*TYPES, ".html", ".webmanifest"} and not file.name.endswith(".test.js"):
            media_type(file.name)
            yield file
    yield from (file for file in (source / name for name in SHARED) if file.is_file())


def expected_assets(source):
    raw = {file.name: regular_bytes(file) for file in runtime_files(source)}
    if "take-canvas.js" in raw and "webcodecs-player.js" not in raw:
        raise ValueError("invalid release inventory, missing ['webcodecs-player.js']")
    outputs = bundle_assets(raw)
    for name in outputs:
        media_type(name)
    return outputs


def verify(folder, source=None):
    # Compare with a freshly derived inventory. Comparing JSON also distinguishes true, 1 and 1.0.
    actual = inventory(folder)
    raw = regular_bytes(folder / MANIFEST, 256 * 1024)
    declared = json.loads(raw.decode("utf-8"), object_pairs_hook=unique_object)
    if json.dumps(declared, sort_keys=True) != json.dumps(actual, sort_keys=True):
        raise ValueError("asset manifest does not match release")
    if source:
        # Browser tests must never pass against an older copy of the page.
        built = {item["path"]: item["sha256"] for item in actual["files"] if item["path"] not in BINDINGS}
        current = {name: hashlib.sha256(data).hexdigest() for name, data in expected_assets(source).items()}
        if built != current:
            raise ValueError("stale web assets, run apps/web/build.sh")
    return hashlib.sha256(raw).hexdigest()


def package(source, staging, packages):
    if {file.name for file in staging.iterdir()} != BINDINGS:
        raise ValueError("unexpected wasm-bindgen output")
    for name, contents in sorted(expected_assets(source).items()):
        with (staging / name).open("xb") as output:
            output.write(contents)
    with (staging / MANIFEST).open("x", encoding="utf-8") as manifest:
        json.dump(inventory(staging), manifest, separators=(",", ":"))
        manifest.write("\n")
    destination = packages / verify(staging)
    try:
        staging.rename(destination)
    except OSError:
        if verify(destination) != destination.name:
            raise
    os.utime(destination, None)
    return destination


def _hash_dirs(packages, current_name):
    entries = []
    for entry in packages.iterdir():
        if not entry.is_symlink() and entry.is_dir() and HEX64_RE.fullmatch(entry.name):
            entries.append((entry.name == current_name, entry.stat().st_mtime_ns, entry))
    entries.sort(key=lambda item: (item[0], item[1], item[2].name), reverse=True)
    return [entry for _, _, entry in entries]


def _retire_dirs(stale, trash):
    trash.mkdir(parents=True, exist_ok=True)
    place = Path(tempfile.mkdtemp(prefix="checklist-web-packages-", dir=trash))
    retired = 0
    for entry in stale:
        try:
            shutil.move(str(entry), str(place / entry.name))
            retired += 1
        except FileNotFoundError:
            continue
    return retired


def prune(packages, current, trash, keep=3):
    """Keep the newest `keep` hash-addressed package directories (always including `current`), retiring older ones to Trash."""
    if keep < 1 or packages.is_symlink() or not packages.is_dir():
        raise ValueError("invalid packages directory")
    current_name = current.resolve().name
    if (packages / current_name).is_dir():
        os.utime(packages / current_name, None)
    stale = _hash_dirs(packages, current_name)[keep:]
    return _retire_dirs(stale, trash) if stale else 0


def stage(package_folder, folder, trash):
    """Make a folder exactly the release. Files that the release no longer has go to the Trash."""
    verify(package_folder)
    names = {file.name for file in package_folder.iterdir()}
    folder.mkdir(parents=True, exist_ok=True)
    stale = [file for file in folder.iterdir() if file.name not in names or file.is_symlink() or not file.is_file()]
    if stale:
        place = Path(tempfile.mkdtemp(prefix="checklist-web-app-", dir=trash))
        for file in stale:
            shutil.move(file, place / file.name)
    for name in sorted(names):
        contents = regular_bytes(package_folder / name)
        if not (folder / name).exists() or regular_bytes(folder / name) != contents:
            (folder / name).write_bytes(contents)
        (folder / name).chmod(0o644)
    verify(folder)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_mutually_exclusive_group(required=True)
    commands.add_argument("--verify", type=Path)
    commands.add_argument("--package", nargs=3, type=Path, metavar=("SOURCE", "STAGING", "PACKAGES"))
    commands.add_argument("--stage", nargs=3, type=Path, metavar=("PACKAGE", "FOLDER", "TRASH"))
    commands.add_argument("--prune", nargs=3, type=Path, metavar=("PACKAGES", "CURRENT", "TRASH"))
    parser.add_argument("--source", type=Path, help="also compare a verified release to the working frontend")
    parser.add_argument("--keep", type=int, default=3, help="number of latest web-package hashes to keep on --prune")
    args = parser.parse_args()
    try:
        if args.verify:
            verify(args.verify, args.source)
        elif args.source:
            parser.error("--source requires --verify")
        elif args.stage:
            stage(*args.stage)
        elif args.prune:
            print(prune(*args.prune, keep=args.keep))
        else:
            print(package(*args.package))
    except (ValueError, OSError) as error:
        parser.error(str(error))


if __name__ == "__main__":
    main()
