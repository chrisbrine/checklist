#!/usr/bin/env python3
"""Capture, sign and verify a remote-client bundle in the fixed Swift workspace."""
import argparse
from fnmatch import fnmatchcase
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

from bounded import LANE, run_bounded, swift_lane


PACKAGE = Path(__file__).resolve().parent.parent
ROOT = PACKAGE.parent.parent
INSTALLED = Path("/Applications/Checklist.app")
PROD_ID = "org.checklist.app"
DEV_ID = "org.checklist.app.remote-dev"
SMOKE_ID = "org.checklist.app.remote-smoke"


def run(*args):
    return subprocess.run(args, check=True, capture_output=True, timeout=30, cwd=PACKAGE)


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
    for folder in ("Sources", "Bundle", "scripts"):
        paths += sorted(path for path in (PACKAGE / folder).rglob("*")
                        if path.is_file() and "__pycache__" not in path.parts)
    return {str(path.relative_to(PACKAGE)): sha(path) for path in paths}


def signed_digest(bundle):
    """Digest sorted paths, executable bits and bytes of the complete signed bundle."""
    files = []
    for path in sorted(bundle.rglob("*")):
        if path.is_symlink():
            raise ValueError("Unexpected symlink in bundle")
        if path.is_file():
            files.append((path.relative_to(bundle).as_posix(), bool(path.stat().st_mode & 0o111), sha(path)))
    return hashlib.sha256(plistlib.dumps(files, fmt=plistlib.FMT_BINARY)).hexdigest()


def sign(path, identity, identifier, entitlements=None):
    args = ["/usr/bin/codesign", "--force", "--sign", identity, "--timestamp=none", "--identifier", identifier]
    if entitlements:
        args += ["--entitlements", str(entitlements)]
    run(*args, str(path))


def verify_arch(binary, universal):
    values = set(run("/usr/bin/lipo", "-archs", str(binary)).stdout.decode().split())
    if universal and values != {"arm64", "x86_64"}:
        raise ValueError("Universal stage requires both arm64 and x86_64")
    if not values or not values.issubset({"arm64", "x86_64"}):
        raise ValueError("Unexpected Mach-O architecture")
    return sorted(values)


def stage(args):
    identity = signing_identity()
    installed_team = team(INSTALLED) if INSTALLED.is_dir() else None
    bundle_id = PROD_ID if args.production else DEV_ID
    name = "Checklist" if args.production else "Checklist Remote (Development)"
    if args.window_smoke:
        if args.profile or args.cli:
            raise ValueError("Window smoke takes only the app")
        bundle_id = SMOKE_ID
        name = "Checklist Remote (Window Smoke)"
    elif not args.profile:
        raise ValueError("Credential-capable staging needs a matching Keychain provisioning profile")
    elif args.production and not args.cli:
        raise ValueError("Production staging needs the qualified universal CLI")

    arches = ["--arch", "arm64", "--arch", "x86_64"] if args.universal or args.production else []
    invocation = ["/usr/bin/nice", "-n", "15", "/usr/bin/swift", "build",
                  "--scratch-path", str(LANE), "--configuration", args.configuration, *arches,
                  "--product", "ChecklistApp"]
    assembly = None
    try:
        with swift_lane(LANE):
            before = sources()
            bin_path = run(*invocation, "--show-bin-path")
            products = Path(bin_path.stdout.decode().strip()).resolve()
            if not products.is_relative_to(LANE.resolve()):
                raise ValueError("SwiftPM's product directory is outside the fixed Swift workspace")
            binary = products / "ChecklistApp"
            exit_code = run_bounded(300, invocation, cwd=PACKAGE)
            if exit_code:
                raise subprocess.CalledProcessError(exit_code, invocation)
            if not stat.S_ISREG(binary.lstat().st_mode):
                raise ValueError("SwiftPM's app product must be a regular file")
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
                raise ValueError("The Swift source changed while building or copying; repeat staging")
            capture = {
                "inputs": before,
                "source_sha256": hashlib.sha256(plistlib.dumps(before, sort_keys=True)).hexdigest(),
                "app_input_sha256": app_sha,
            }
        app_arches = verify_arch(app, args.universal or args.production)

        # A provisional signature resolves a certificate selection to its team without
        # displaying certificate names or fingerprints.
        sign(app, identity, bundle_id)
        selected_team = team(app)
        if installed_team is not None and selected_team != installed_team:
            raise ValueError("Remote stage signer differs from the working installation")
        group = "" if args.window_smoke else f"{selected_team}.{bundle_id}"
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
            sign(nested, identity, bundle_id + ".cli")
            if team(nested) != selected_team:
                raise ValueError("App and CLI signing teams differ")

        entitlements = None if args.window_smoke else {
            "com.apple.application-identifier": group,
            "com.apple.developer.team-identifier": selected_team,
            "keychain-access-groups": [group],
        }
        if args.profile:
            profile_bytes = run("/usr/bin/security", "cms", "-D", "-i", str(args.profile.resolve())).stdout
            profile = plistlib.loads(profile_bytes)["Entitlements"]
            if not fnmatchcase(group, profile.get("com.apple.application-identifier", "")) or not any(
                fnmatchcase(group, pattern) for pattern in profile.get("keychain-access-groups", [])
            ):
                raise ValueError("Profile does not authorize this bundle and its Keychain access group")
            shutil.copy2(args.profile, contents / "embedded.provisionprofile")

        info = plistlib.loads((PACKAGE / "Bundle/Info.plist").read_bytes())
        info.update({
            "CFBundleIdentifier": bundle_id, "CFBundleName": name, "CFBundleDisplayName": name,
            "CFBundleVersion": "1", "ChecklistKeychainAccessGroup": group,
            "ChecklistSourceFingerprint": capture["source_sha256"],
        })
        (contents / "Info.plist").write_bytes(plistlib.dumps(info))
        resources = contents / "Resources"
        resources.mkdir()
        (resources / "BuildManifest.plist").write_bytes(plistlib.dumps({
            **capture,
            "cli_input_sha256": cli_sha or "", "architectures": app_arches, "bundle_id": bundle_id,
        }))
        if before != sources():
            raise ValueError("The stage inputs changed before signing; repeat staging")
        entitlement_path = None
        if entitlements:
            entitlement_path = assembly / "AppEntitlements.plist"
            entitlement_path.write_bytes(plistlib.dumps(entitlements))
        sign(bundle, identity, bundle_id, entitlement_path)
        run("/usr/bin/codesign", "--verify", "--deep", "--strict", str(bundle))
        if team(bundle) != selected_team:
            raise ValueError("The final app signing team differs")
        actual = run("/usr/bin/codesign", "-d", "--entitlements", "-", "--xml", str(bundle)).stdout
        if (plistlib.loads(actual) if actual else None) != entitlements:
            raise ValueError("The signed Keychain entitlement differs from the stage selection")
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
    parser.add_argument("--universal", action="store_true")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--production", action="store_true")
    mode.add_argument("--window-smoke", action="store_true", help="Isolated signed window check with credentials disabled")
    parser.add_argument("--cli", type=Path, help="Qualified checklist CLI to bundle")
    parser.add_argument("--profile", type=Path, help="Provisioning profile for the selected stage")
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
