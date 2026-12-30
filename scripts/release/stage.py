"""Build native binaries into a fresh release staging tree using a warm Cargo target."""
import argparse
import json
import os
import shutil
import subprocess
import sys
from pathlib import Path

from bundles import PROGRAM, SERVER, check_plist
from manifest import DARWIN, LINUX, STATIC, WINDOWS
from signatures import require

REPO = Path(__file__).resolve().parents[2]
TRIPLES = {STATIC: "x86_64-unknown-linux-musl", WINDOWS: "x86_64-pc-windows-msvc"}
MAC_TARGETS = ["x86_64-apple-darwin", "aarch64-apple-darwin"]


def binary_owners(project, names):
    args = ["cargo", "metadata", "--locked", "--offline", "--no-deps", "--format-version", "1"]
    metadata = json.loads(subprocess.check_output(args, cwd=project))
    owners = {}
    for package in metadata["packages"]:
        for target in package["targets"]:
            name = target["name"]
            if name in names and "bin" in target["kind"]:
                require(name not in owners, f"ambiguous binary: {name}")
                owners[name] = package["name"]
    require(owners.keys() == set(names), f"missing Cargo binaries: {sorted(set(names) - owners.keys())}")
    return owners


def build_plan(component, names, triple=None):
    project = REPO / ("server" if component in ("cli", "server-bundle") else "apps/" + component)
    owners = binary_owners(project, names)
    target = Path(os.environ.get("CARGO_TARGET_DIR", REPO / "server/target")).resolve()
    args = ["cargo", "build", "--locked", "--release", "--target-dir", str(target)]
    if triple:
        args.extend(("--target", triple))
        target = target / triple
    for name in names:
        args.extend(("-p", owners[name], "--bin", name))
    return project, args, target / "release"


def cargo(component, names, triple=None):
    project, args, output = build_plan(component, names, triple)
    subprocess.run(args, cwd=project, check=True)
    return output


def stage_programs(stage, component, platform):
    dest = stage / component / platform
    dest.mkdir(parents=True)
    names = SERVER if component == "server-bundle" else (PROGRAM[component],)
    if platform == DARWIN:
        name, = names
        paths = [cargo(component, names, arch) / name for arch in MAC_TARGETS]
        subprocess.run(["lipo", "-create", *paths, "-output", dest / name], check=True)
        return
    source = cargo(component, names, TRIPLES.get(platform))
    for name in names:
        filename = name + (".exe" if platform == WINDOWS else "")
        shutil.copyfile(source / filename, dest / filename)


def stage_linux(stage):
    stage_programs(stage, "server-bundle", LINUX)
    for component in ("cli", "relay"):
        stage_programs(stage, component, STATIC)
    stage_programs(stage, "desktop", LINUX)
    path = subprocess.check_output([REPO / "apps/web/build.sh", "--target", "web"],
                                   cwd=REPO, text=True).strip().splitlines()[-1]
    shutil.copytree(path, stage / "web-bundle" / "any", symlinks=True)


def import_native(source, stage):
    for component in PROGRAM:
        for platform in (DARWIN, WINDOWS):
            folder = source / component / platform
            require(not folder.is_symlink(), "invalid native stage")
            shutil.copytree(folder, stage / component / platform, symlinks=True)
    for name in ("mac.json", "mac.json.sig"):
        shutil.copyfile(source / name, stage / name)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--staging-dir", type=Path, required=True)
    parser.add_argument("--signed-app", type=Path)
    args = parser.parse_args()
    stage = args.staging_dir
    if sys.platform == "darwin":
        require(args.signed_app is not None, "supply signed Checklist.app")
        check_plist(args.signed_app / "Contents/Info.plist")
        for component in ("cli", "relay"):
            stage_programs(stage, component, DARWIN)
        shutil.copytree(args.signed_app, stage / "desktop" / DARWIN / "Checklist.app", symlinks=True)
    elif sys.platform == "win32":
        for component in PROGRAM:
            stage_programs(stage, component, WINDOWS)
    else:
        require(sys.platform == "linux", "unsupported build host")
        stage_linux(stage)


if __name__ == "__main__":
    main()
