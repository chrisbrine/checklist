#!/usr/bin/env python3
"""Capture, sign and verify a remote-client bundle in the fixed Swift workspace."""
import argparse
import hashlib
import os
from pathlib import Path
import plistlib
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import uuid

import web_assets
from desktop_product import PERMIT_KEYS, PROD_ID, checked_desktop, verify_desktop_layout

from bounded import LANE, run_bounded, swift_lane
from bundle_icon import include_icon_source, stage_icon


PACKAGE = Path(__file__).resolve().parent.parent
ROOT = PACKAGE.parent.parent
INSTALLED = Path("/Applications/Checklist.app")
DEV_ID = "org.checklist.app.remote-dev"
SMOKE_ID = "org.checklist.app.remote-smoke"
PROD_TEAM = "M97PTQ2G59"
PERMIT_FIELDS = {"id", "intent_sha256", "owner_issuer", "authority_epoch"}


def run(*args, lock_fds=()):
    return subprocess.run(args, check=True, capture_output=True, timeout=30, cwd=PACKAGE, pass_fds=lock_fds)


def signing_identity():
    configured = ROOT / ".local/build/signing-identity"
    if "CHECKLIST_SIGN_IDENTITY" in os.environ:
        identity = os.environ["CHECKLIST_SIGN_IDENTITY"].strip()
    elif configured.exists():
        metadata = configured.lstat()
        if not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != os.getuid():
            raise ValueError("Signing selection must be an owned regular file")
        identity = configured.read_text().strip()
    else:
        identity = ""
    if not identity or identity == "-" or "\n" in identity or "\r" in identity:
        raise ValueError("Use the current Checklist team signing selection")
    return identity


def team(path):
    inspection = run("/usr/bin/codesign", "-d", "--verbose=4", str(path))
    match = re.search(rb"^TeamIdentifier=([A-Z0-9]{10})$", inspection.stderr, re.M)
    if not match:
        raise ValueError("The signed bundle or executable has no team")
    return match[1].decode("ascii")


def sha(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def sources():
    paths = [PACKAGE / "Package.swift"]
    for folder in ("Sources", "Bundle", "scripts", "Bridge"):
        paths += sorted(p for p in (PACKAGE / folder).rglob("*") if p.is_file() and "__pycache__" not in p.parts)
    inputs = {str(p.relative_to(PACKAGE)): sha(p) for p in paths}
    desktop = ROOT / "apps/desktop"
    for folder in ("src", "Cargo.toml", "Cargo.lock", "build.rs"):
        item = desktop / folder
        for source in (item.rglob("*") if item.is_dir() else [item]):
            if source.is_file():
                inputs[str(source.relative_to(ROOT))] = sha(source)
    return include_icon_source(ROOT, inputs, sha)


def signed_digest(bundle):
    """Digest sorted paths, executable bits and bytes of the complete signed bundle."""
    files = []
    for path in sorted(bundle.rglob("*")):
        if path.is_symlink():
            raise ValueError("Unexpected symlink in bundle")
        if path.is_file():
            files.append((path.relative_to(bundle).as_posix(), bool(path.stat().st_mode & 0o111), sha(path)))
    return hashlib.sha256(plistlib.dumps(files, fmt=plistlib.FMT_BINARY)).hexdigest()


def production_requirement(identifier):
    return (f'identifier "{identifier}" and anchor apple generic'
            ' and certificate 1[field.1.2.840.113635.100.6.2.6] exists'
            ' and certificate leaf[field.1.2.840.113635.100.6.1.13] exists'
            f' and certificate leaf[subject.OU] = "{PROD_TEAM}"')


def sign(path, identity, identifier, *, hardened_runtime=False, requirement=None):
    args = ["/usr/bin/codesign", "--force", "--sign", identity, "--timestamp=none", "--identifier", identifier]
    if hardened_runtime:
        args += ["--options", "runtime"]
    if requirement is not None:
        args += ["--requirements", f"=designated => {requirement}"]
    run(*args, str(path))


def verify_signed(path, architectures, requirement=None):
    verification = ["/usr/bin/codesign", "--verify", "--strict", "--all-architectures"]
    if requirement is not None:
        verification += ["-R", "=" + requirement]
    run(*verification, str(path))
    for arch in architectures:
        display = ["/usr/bin/codesign", "-d", "--arch", arch]
        if requirement is not None:
            details = run(*display, "--verbose=4", str(path)).stderr
            flags = re.search(rb"\bflags=0x[0-9a-f]+\(([^)]+)\)", details)
            if not flags or b"runtime" not in flags[1].split(b","):
                raise ValueError("The production executable lacks Hardened Runtime")
        entitlements = run(*display, "--entitlements", "-", "--xml", str(path)).stdout
        if entitlements and plistlib.loads(entitlements):
            raise ValueError("The signed executable has unexpected entitlements")


class UniqueFields(dict):
    def __setitem__(self, key, value):
        if key in self:
            raise ValueError("Duplicate machine permit field")
        super().__setitem__(key, value)


def valid_uuid(value):
    return isinstance(value, str) and re.fullmatch(r"[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}", value) is not None


def valid_permit(row):
    if not isinstance(row, dict) or row.keys() != PERMIT_FIELDS or not all(isinstance(v, str) for v in row.values()):
        return False
    epoch = row["authority_epoch"]
    return (valid_uuid(row["id"]) and valid_uuid(row["owner_issuer"])
            and re.fullmatch(r"[0-9a-f]{64}", row["intent_sha256"]) is not None
            and re.fullmatch(r"[1-9][0-9]{0,18}", epoch) is not None and int(epoch) <= 2**63 - 1)


def approval_permits(path):
    if path is None:
        return {}
    descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(descriptor, "rb") as stream:
        attributes = os.fstat(stream.fileno())
        if (not stat.S_ISREG(attributes.st_mode) or attributes.st_nlink != 1
                or attributes.st_uid != os.getuid() or attributes.st_mode & 0o022):
            raise ValueError("Machine permits must be in an owned, protected regular file")
        content = stream.read(65537)
    if len(content) > 65536:
        raise ValueError("Machine permit file exceeds 64 KiB")
    try:
        values = plistlib.loads(content, dict_type=UniqueFields)
    except (ValueError, plistlib.InvalidFileException):
        raise ValueError("Invalid machine permit property list") from None
    if not isinstance(values, dict) or not values or not values.keys() <= PERMIT_KEYS:
        raise ValueError("Unknown machine permit list")
    identifiers = set()
    for entries in values.values():
        if not isinstance(entries, list) or not 1 <= len(entries) <= 2 or not all(map(valid_permit, entries)):
            raise ValueError("Invalid machine permit entries")
        for row in entries:
            if row["id"] in identifiers:
                raise ValueError("Machine permit IDs must be distinct")
            identifiers.add(row["id"])
    return values


def verify_arch(binary, universal):
    values = set(run("/usr/bin/lipo", "-archs", str(binary)).stdout.decode().split())
    if universal and values != {"arm64", "x86_64"}:
        raise ValueError("Universal stage requires both arm64 and x86_64")
    if not values or not values.issubset({"arm64", "x86_64"}):
        raise ValueError("Unexpected Mach-O architecture")
    return sorted(values)


def verify_no_keychain_imports(binary):
    imports = run("/usr/bin/nm", "-arch", "all", "-u", str(binary)).stdout
    if re.search(rb"\b_(?:SecItem|SecKeychain|SecACL|SecTrustedApplication|SecAccess(?!Control))\w*", imports):
        raise ValueError("The app executable imports a Keychain API")


def bundle_version(bundle_id):
    """Give Launch Services a newer build when the production executable changes."""
    if bundle_id != PROD_ID or not INSTALLED.is_dir():
        return "1"
    info = plistlib.loads((INSTALLED / "Contents/Info.plist").read_bytes())
    version = info.get("CFBundleVersion")
    if not isinstance(version, str) or not re.fullmatch(r"[0-9]+(?:\.[0-9]+){0,2}", version):
        raise ValueError("Installed Checklist build number is invalid")
    return str(int(version.split(".")[0]) + 1)


def bundle_resources(contents, capture, identity, permits, cli_sha, app_arches):
    bundle_id, name = identity
    info = plistlib.loads((PACKAGE / "Bundle/Info.plist").read_bytes())
    info.update({"CFBundleIdentifier": bundle_id, "CFBundleName": name, "CFBundleDisplayName": name,
                 "CFBundleVersion": bundle_version(bundle_id), "ChecklistSourceFingerprint": capture["source_sha256"]})
    info.update(permits)
    resources = contents / "Resources"
    resources.mkdir()
    info["ChecklistWebManifestSHA256"] = web_assets.stage(resources)
    (contents / "Info.plist").write_bytes(plistlib.dumps(info))
    icon_sha = stage_icon(ROOT, resources, info, sha)
    (resources / "BuildManifest.plist").write_bytes(plistlib.dumps({
        **capture, "icon_input_sha256": icon_sha, "cli_input_sha256": cli_sha or "",
        "architectures": app_arches, "bundle_id": bundle_id,
    }))
    return resources


def build_product(args, lock_fds):
    if getattr(args, "desktop", False):
        web_assets.verify_desktop(PACKAGE / "WebApp")
        return checked_desktop(args, ROOT.parent, sha)
    arches = ["--arch", "arm64", "--arch", "x86_64"] if args.universal or args.production else []
    invocation = ["/usr/bin/nice", "-n", "15", "/usr/bin/swift", "build",
                  "--scratch-path", str(LANE), "--configuration", args.configuration, *arches,
                  "-Xswiftc", "-warnings-as-errors", "--product", "ChecklistApp"]
    bin_path = run(*invocation, "--show-bin-path", lock_fds=lock_fds)
    products = Path(bin_path.stdout.decode().strip()).resolve()
    if not products.is_relative_to(LANE.resolve()):
        raise ValueError("SwiftPM's product directory is outside the fixed Swift workspace")
    binary = products / "ChecklistApp"
    exit_code = run_bounded(300, invocation, cwd=PACKAGE, lock_fds=lock_fds)
    if exit_code:
        raise subprocess.CalledProcessError(exit_code, invocation)
    if not stat.S_ISREG(binary.lstat().st_mode):
        raise ValueError("SwiftPM's app product must be a regular file")
    return binary


def stage(args):
    identity = signing_identity()
    installed_team = team(INSTALLED) if not args.window_smoke and INSTALLED.is_dir() else None
    bundle_id = PROD_ID if args.production else DEV_ID
    name = "Checklist" if args.production else "Checklist Remote (Development)"
    if args.window_smoke:
        if args.cli:
            raise ValueError("Window smoke takes only the app")
        bundle_id = SMOKE_ID
        name = "Checklist Remote (Window Smoke)"
    elif args.production and not args.cli:
        raise ValueError("Production staging needs the qualified universal CLI")
    if args.permits is not None and not args.production:
        raise ValueError("Machine permits require production staging")
    permits = approval_permits(args.permits)

    assembly = None
    try:
        with swift_lane(LANE) as lock_fds:
            before = sources()
            binary = build_product(args, lock_fds)
            binary_sha = sha(binary)

            assembly = Path(tempfile.mkdtemp(prefix="stage-", dir=LANE))
            bundle = assembly / f"{name}.app"
            contents = bundle / "Contents"
            macos = contents / "MacOS"
            macos.mkdir(parents=True)
            app = macos / "ChecklistApp"
            shutil.copy2(binary, app)
            app_sha = sha(app)
            if app_sha != binary_sha:
                raise ValueError("Staged app executable differs from the build product")
            if before != sources():
                raise ValueError("The Mac source changed while building or copying; repeat staging")
            capture = {
                "inputs": before,
                "source_sha256": hashlib.sha256(plistlib.dumps(before, sort_keys=True)).hexdigest(),
                "app_input_sha256": app_sha,
            }
        app_arches = verify_arch(app, args.universal or args.production)
        verify_no_keychain_imports(app)

        # A provisional signature resolves a certificate selection to its team without
        # displaying certificate names or fingerprints.
        sign(app, identity, bundle_id)
        selected_team = team(app)
        if installed_team is not None and selected_team != installed_team:
            raise ValueError("Remote stage signer differs from the working installation")
        if args.production and selected_team != PROD_TEAM:
            raise ValueError("Production staging requires the approved Developer ID team")
        cli_sha = None
        if args.cli:
            cli = args.cli.resolve()
            if verify_arch(cli, args.universal or args.production) != app_arches:
                raise ValueError("The app and CLI slices differ")
            nested = macos / "checklist"
            shutil.copy2(cli, nested)
            cli_sha = sha(cli)
            if sha(nested) != cli_sha:
                raise ValueError("Staged CLI differs from the supplied product")
            cli_id = bundle_id + ".cli"
            cli_requirement = production_requirement(cli_id) if args.production else None
            sign(nested, identity, cli_id, hardened_runtime=True, requirement=cli_requirement)
            if team(nested) != selected_team:
                raise ValueError("App and CLI signing teams differ")
            verify_signed(nested, app_arches, cli_requirement)

        resources = bundle_resources(contents, capture, (bundle_id, name), permits, cli_sha, app_arches)
        if before != sources():
            raise ValueError("The stage inputs changed before signing; repeat staging")
        requirement = production_requirement(bundle_id) if args.production else None
        sign(bundle, identity, bundle_id, hardened_runtime=args.production, requirement=requirement)
        run("/usr/bin/codesign", "--verify", "--deep", "--strict", str(bundle))
        if team(bundle) != selected_team:
            raise ValueError("The final app signing team differs")
        verify_signed(bundle, app_arches, requirement)
        if getattr(args, "desktop", False):
            verify_desktop_layout(contents, permits, verify_arch)
        else:
            web_assets.verify(resources / "WebApp")
        digest = signed_digest(bundle)
        (assembly / "signed-bundle.sha256").write_text(digest + "\n")
        print(f"Stage: {bundle}")
        print(f"Signed bundle SHA-256: {digest}")
        print(f"Architecture: {', '.join(app_arches)}")
    except BaseException:
        if assembly is not None:
            trash = Path.home() / ".Trash" / f"Checklist-5C-stage-{uuid.uuid4()}"
            assembly.rename(trash)
        raise


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--configuration", choices=("debug", "release"), default="debug")
    parser.add_argument("--desktop", action="store_true", help="Use the checked universal desktop release")
    parser.add_argument("--universal", action="store_true")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--production", action="store_true")
    mode.add_argument("--window-smoke", action="store_true", help="Isolated signed window check with credentials disabled")
    parser.add_argument("--cli", type=Path, help="Qualified checklist CLI to bundle")
    parser.add_argument("--permits", type=Path, help="Reviewed public machine permits to seal in a production bundle")
    try:
        stage(parser.parse_args())
    except subprocess.CalledProcessError as error:
        # Command arguments can contain a signing identity.
        print(f"Stage command failed: {Path(error.cmd[0]).name}, exit {error.returncode}", file=sys.stderr)
        return 1
    except (OSError, ValueError, subprocess.TimeoutExpired) as error:
        print(f"Stage failed: {type(error).__name__}", file=sys.stderr)
        if isinstance(error, ValueError):
            print(str(error), file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
