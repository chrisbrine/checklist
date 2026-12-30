"""Only extract the v1 inventory. Never use member paths as arbitrary destinations."""
import hashlib
import re
import shutil
import stat
import tarfile
import zipfile

from channel_client import manifest, require
from bundles import PROGRAM, SERVER, binary, web_files


def selection(target):
    if target == manifest.LINUX:
        return [("server-bundle", target), ("web-bundle", "any")]
    require(target in manifest.CLIENTS, "unknown host")
    return [("cli", target), ("relay", target)]


def programs(target):
    suffix = ".exe" if target == manifest.WINDOWS else ""
    return [PROGRAM[name] + suffix for name in ("cli", "relay")]


def extract_tar(path, dest, names, web_prefix=None):
    remaining = 2**31
    with tarfile.open(path, "r|gz") as archive:
        for count, entry in enumerate(archive, 1):
            remaining -= entry.size
            require(count <= 261 and remaining >= 0 and entry.size > 0
                    and entry.type in (tarfile.REGTYPE, tarfile.AREGTYPE), "invalid tar member")
            name = entry.name
            if name not in names:
                require(web_prefix is not None and name.startswith(web_prefix)
                        and re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]{0,127}",
                                         name[len(web_prefix):]), "unknown archive entry")
            with archive.extractfile(entry) as source, (dest / name).open("xb") as output:
                shutil.copyfileobj(source, output)


def extract_program(path, dest, name, target):
    if target == manifest.WINDOWS:
        with zipfile.ZipFile(path) as archive:
            require(archive.namelist() == [name], "unexpected ZIP inventory")
            entry = archive.getinfo(name)
            require(entry.file_size <= 2**29 and stat.S_ISREG(entry.external_attr >> 16),
                    "invalid ZIP member")
            with archive.open(entry) as source, (dest / name).open("xb") as output:
                shutil.copyfileobj(source, output)
    else:
        extract_tar(path, dest, {name})
    executable(dest / name, target)


def executable(path, target):
    binary(path, target)
    path.chmod(0o755)


def web_inventory(folder):
    (folder / "manifest.json").rename(folder / "asset-manifest.json")
    files = web_files(folder)
    return {name: digest(path) for name, path in files.items()}


def digest(path):
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").digest()


def server(folder, candidate, archives):
    web = candidate / "web-bundle"
    web.mkdir()
    extract_tar(archives[0], candidate, SERVER, "web-bundle/")
    for name in SERVER:
        executable(candidate / name, manifest.LINUX)
    standalone = folder / "standalone"
    standalone.mkdir()
    extract_tar(archives[1], standalone, (), "")
    require(web_inventory(web) == web_inventory(standalone), "web bundles differ")


def unpack(folder, target):
    candidate = folder / "candidate"
    candidate.mkdir()
    archives = [folder / manifest.filename(*spec) for spec in selection(target)]
    if target == manifest.LINUX:
        server(folder, candidate, archives)
    else:
        for archive, name in zip(archives, programs(target), strict=True):
            extract_program(archive, candidate, name, target)
    return candidate


def snapshot(folder, target):
    """Host hooks can prepare config, but must preserve every signed program and web asset."""
    names = SERVER if target == manifest.LINUX else programs(target)
    paths = [folder / name for name in names]
    if target == manifest.LINUX:
        web = folder / "web-bundle"
        require(web.is_dir() and not web.is_symlink(), "invalid web directory")
        paths.extend(web.iterdir())
    require(all(path.is_file() and not path.is_symlink() for path in paths), "unexpected file type")
    return {path.relative_to(folder): digest(path) for path in paths}
