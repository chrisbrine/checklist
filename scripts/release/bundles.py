"""Validate staged binaries without running them and build deterministic archives."""
import gzip
import hashlib
import json
import plistlib
import shutil
import struct
import tarfile
import zipfile

from manifest import DARWIN, STATIC, TARGETS, WINDOWS, describe, filename
from signatures import matches, require

SERVER = ("checklist-server", "checklist-web-gateway", "checklist-transfer-edge",
          "checklist-integration-edge")
PROGRAM = {"cli": "checklist", "relay": "checklist-relay", "desktop": "checklist-desktop"}
APP = "Checklist.app/Contents/"
MAC_BINARY = APP + "MacOS/ChecklistApp"
MAC_HELPER = APP + "MacOS/checklist"
PERMIT_KEYS = {
    "ChecklistMachineApprovalPermits", "ChecklistMachineRevocationPermits", "ChecklistMachineHostPermits",
    "ChecklistComputerRenamePermits", "ChecklistMachineGrantPermits",
}


def check_plist(path):
    info = plistlib.loads(path.read_bytes())
    require(isinstance(info, dict) and info.get("CFBundleExecutable") == "ChecklistApp",
            "wrong Mac bundle executable")
    require(PERMIT_KEYS.isdisjoint(info), "installation permits forbidden in distribution builds")


def inventory(folder):
    require(folder.is_dir() and not folder.is_symlink(), "invalid staging root")
    result = {}
    for path in sorted(folder.rglob("*")):
        require(not path.is_symlink(), "symlink in staging")
        if path.is_dir():
            continue
        require(path.is_file(), "non-regular staged file")
        name = path.relative_to(folder).as_posix()
        matches(name, r"[A-Za-z0-9_@+./ -]+")
        result[name] = path
    return result


def check_elf(data, static):
    require(data[:6] == b"\x7fELF\x02\x01" and data[18:20] == b">\x00", "expected AMD64 ELF")
    require(data[16:18] in (b"\x02\x00", b"\x03\x00"), "expected executable")
    offset, = struct.unpack_from("<Q", data, 32)
    size, count = struct.unpack_from("<HH", data, 54)
    require(size == 56 and count and offset + size * count <= len(data), "bad program headers")
    types = {struct.unpack_from("<I", data, offset + size * i)[0] for i in range(count)}
    require(1 in types and (not static or 3 not in types), "expected loadable or static ELF")


def check_mach(data):
    require(data[:8] == bytes.fromhex("cafebabe00000002"), "expected universal Mach-O")
    cpus = set()
    for pos in (8, 28):
        cpu, _, start, size, _ = struct.unpack_from(">5I", data, pos)
        require(size >= 32 and start + size <= len(data), "truncated slice")
        header = data[start:start + 16]
        require(header[:8] == struct.pack("<II", 0xfeedfacf, cpu)
                and header[12:16] == b"\x02\0\0\0", "wrong Mach-O slice")
        cpus.add(cpu)
    require(cpus == {0x01000007, 0x0100000c}, "missing arm64 or x86_64")


def binary(path, platform):
    data = path.read_bytes()
    require(len(data) >= 64, "short binary")
    if platform == WINDOWS:
        start, = struct.unpack_from("<I", data, 60)
        require(data[:2] == b"MZ" and data[start:start+6] == b"PE\0\0\x64\x86"
                and data[start+24:start+26] == b"\x0b\x02", "expected AMD64 PE32+")
    elif platform == DARWIN:
        check_mach(data)
    else:
        check_elf(data, platform == STATIC)


def web_files(folder):
    files = inventory(folder)
    raw = files.pop("asset-manifest.json").read_bytes()
    manifest = json.loads(raw)
    required = {"index.html", "main.js", "checklist_web_core.js", "checklist_web_core_bg.wasm"}
    require(required <= files.keys() and manifest["schema_version"] == 1, "incomplete web bundle")
    require(files["checklist_web_core_bg.wasm"].read_bytes()[:8] == b"\0asm\1\0\0\0", "bad Wasm")
    require(len(manifest["files"]) == len(files), "incorrect web file count")
    seen = set()
    for row in manifest["files"]:
        name = row["path"]
        data = files[name].read_bytes()
        require(row["bytes"] == len(data) and row["sha256"] == hashlib.sha256(data).hexdigest(),
                "web inventory mismatch")
        seen.add(name)
    require(seen == files.keys(), "incomplete web inventory")
    return {"manifest.json": folder / "asset-manifest.json", **files}


def programs(stage, component, platform):
    files = inventory(stage / component / platform)
    if component == "desktop" and platform == DARWIN:
        require(all(name.startswith(APP) for name in files), "unexpected app file")
        names = [MAC_BINARY, MAC_HELPER]
        require(set(names + [APP + "Info.plist", APP + "_CodeSignature/CodeResources"]) <= files.keys(),
                "incomplete Mac bundle")
        check_plist(files[APP + "Info.plist"])
        require(files[APP + "_CodeSignature/CodeResources"].stat().st_size > 0, "empty app signature")
    else:
        names = SERVER if component == "server-bundle" else [
            PROGRAM[component] + (".exe" if platform == WINDOWS else "")]
        require(set(names) == files.keys(), "unexpected binary inventory")
    for name in names:
        binary(files[name], platform)
    return files, set(names)


def write_tar(stream, files, executables):
    with gzip.GzipFile(filename="", fileobj=stream, mode="wb", mtime=0) as gz:
        with tarfile.open(fileobj=gz, mode="w", format=tarfile.PAX_FORMAT) as archive:
            for name, path in sorted(files.items()):
                header = tarfile.TarInfo(name)
                header.size = path.stat().st_size
                header.mode = 0o755 if name in executables else 0o644
                with path.open("rb") as data:
                    archive.addfile(header, data)


def write_zip(stream, files, executables):
    with zipfile.ZipFile(stream, "w") as archive:
        for name, path in sorted(files.items()):
            header = zipfile.ZipInfo(name)
            header.create_system = 3
            header.external_attr = (0o100755 if name in executables else 0o100644) << 16
            header.compress_type = zipfile.ZIP_DEFLATED
            with path.open("rb") as source, archive.open(header, "w") as target:
                shutil.copyfileobj(source, target)


def build(stage, root):
    web = web_files(stage / "web-bundle" / "any")
    artifacts = {}
    for component, targets in TARGETS.items():
        artifacts[component] = {}
        for platform in targets:
            if component == "web-bundle":
                files, executable = web, set()
            else:
                files, executable = programs(stage, component, platform)
            if component == "server-bundle":
                files.update({"web-bundle/" + name: path for name, path in web.items()})
            path = root / filename(component, platform)
            with path.open("xb") as stream:
                writer = write_zip if platform == WINDOWS else write_tar
                writer(stream, files, executable)
            artifacts[component][platform] = describe(path)
    return artifacts
