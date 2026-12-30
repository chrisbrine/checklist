"""Bind the signed stage to both universal build products from this upload."""
import os
import plistlib
import stat

import web_assets

PROD_ID = "org.checklist.app"
PERMIT_KEYS = {
    "ChecklistMachineApprovalPermits", "ChecklistMachineRevocationPermits", "ChecklistMachineHostPermits",
    "ChecklistComputerRenamePermits", "ChecklistMachineGrantPermits",
}


def checked_desktop(args, cache, sha):
    if not args.production or not args.cli or args.configuration != "release":
        raise ValueError("Desktop packaging needs the production release and CLI")
    if not os.environ.get("FLEET_CHECKLIST_MAC_LEASE_FD"):
        raise ValueError("Desktop packaging requires the deployment lease")
    products = args.cli.parent
    if (products.name != "products" or not products.parent.name.startswith("incoming.")
            or products.parent.parent != cache or products.resolve() != products or args.cli.name != "checklist"):
        raise ValueError("Desktop products must come from the checked upload")
    return verify_products(products, sha)


def verify_products(products, sha):
    binary = products / "checklist-desktop"
    cli = products / "checklist"
    for product in (binary, cli):
        if not stat.S_ISREG(product.lstat().st_mode):
            raise ValueError("Unexpected desktop product type")
    expected = "".join(f"{sha(p)}  {p.name}\n" for p in (binary, cli))
    if (products / "SHA256SUMS").read_text() != expected:
        raise ValueError("Desktop product differs from the checked output")
    return binary


def verify_desktop_layout(contents, permits, verify_arch):
    info = plistlib.loads((contents / "Info.plist").read_bytes())
    if info.get("CFBundleIdentifier") != PROD_ID or info.get("CFBundleExecutable") != "ChecklistApp":
        raise ValueError("Unexpected desktop bundle identity")
    if {k: info[k] for k in PERMIT_KEYS & info.keys()} != permits:
        raise ValueError("Unexpected machine permits")
    if info.get("ChecklistWebManifestSHA256") != web_assets.reviewed():
        raise ValueError("Unexpected desktop asset pin")
    for name in ("ChecklistApp", "checklist"):
        binary = contents / "MacOS" / name
        if binary.lstat().st_mode != (stat.S_IFREG | 0o755):
            raise ValueError("Expected a mode 0755 desktop executable")
        print(f"{name} mode 0755, slices {', '.join(verify_arch(binary, True))}")
    count = web_assets.verify_desktop(contents / "Resources/WebApp")
    print(f"Verified {PROD_ID}, {len(permits)} permit keys, {count} assets, {web_assets.reviewed()}")
