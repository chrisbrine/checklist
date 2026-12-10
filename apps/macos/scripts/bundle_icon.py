"""Package and verify the Checklist macOS application icon."""
from pathlib import Path
import shutil
import stat


def icon_path(root: Path) -> Path:
    return root / "Resources/AppIcon.icns"


def include_icon_source(root: Path, entries: dict, sha_fn) -> dict:
    icon = icon_path(root)
    if not icon.is_symlink() and icon.is_file():
        entries["Resources/AppIcon.icns"] = sha_fn(icon)
    return entries


def stage_icon(root: Path, resources: Path, info: dict, sha_fn) -> str:
    if info.get("CFBundleIconFile") != "AppIcon":
        raise ValueError("The application icon is not declared in Info.plist")
    source = icon_path(root)
    if not source.exists() or not stat.S_ISREG(source.lstat().st_mode):
        raise ValueError("Missing Resources/AppIcon.icns")
    expected = sha_fn(source)
    target = resources / "AppIcon.icns"
    shutil.copy2(source, target)
    if sha_fn(target) != expected:
        raise ValueError("Staged AppIcon.icns differs from Resources/AppIcon.icns")
    return expected
