"""Shared security validation helpers for Mac host install, pairing, and retirement."""

import base64
import hashlib
import json
import os
import re
import stat
import subprocess
import uuid

ORIGIN = "https://checklist.nalgrove.home.arpa:8443"
TEAM = "M97PTQ2G59"
CONFIG_LIMIT = 64 * 1024
PEM = re.compile(
    r"-----BEGIN CERTIFICATE-----\n((?:[A-Za-z0-9+/]{1,64}={0,2}\n)+)-----END CERTIFICATE-----\n?"
)


class ValidationError(ValueError):
    """Refusal raised when a Mac host security or format invariant does not hold."""


def require(condition, reason):
    if not condition:
        raise ValidationError(reason)


def unique(pairs):
    output = dict(pairs)
    require(len(output) == len(pairs), "duplicate JSON key")
    return output


def object_fields(value, required, optional=()):
    return isinstance(value, dict) and set(required) <= value.keys() <= set(required) | set(optional)


def identifier(value):
    return isinstance(value, str) and bool(re.fullmatch(r"[0-9A-Za-z_.-]{1,160}", value))


def valid_uuid(value):
    if not isinstance(value, str):
        return False
    try:
        parsed = uuid.UUID(value)
    except ValueError:
        return False
    return parsed.int != 0 and str(parsed) == value


def digest(value):
    return isinstance(value, str) and bool(re.fullmatch(r"[0-9a-f]{64}", value))


def canonical_json(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":")).encode()


def workspace_digest(ref, info):
    payload = ["checklist-cli-workspace-v1", ref, str(info.st_dev), str(info.st_ino)]
    return hashlib.sha256(canonical_json(payload)).hexdigest()


def command(args, timeout=35, **kwargs):
    return subprocess.run(
        args,
        check=True,
        timeout=timeout,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        **kwargs,
    ).stdout


def read_file(path, limit, owner=None, mode=None, *, uid=None, no_group_other_write=False):
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    try:
        source = os.fdopen(fd, "rb")
    except BaseException:
        os.close(fd)
        raise
    with source:
        info = os.fstat(source.fileno())
        require(stat.S_ISREG(info.st_mode) and info.st_nlink == 1, "unexpected file type or hard link")
        require(owner is None or (info.st_uid, info.st_gid) == owner, "file ownership differs")
        require(uid is None or info.st_uid == uid, "file ownership differs")
        require(not no_group_other_write or info.st_mode & 0o022 == 0, "file is writable by another user")
        require(mode is None or stat.S_IMODE(info.st_mode) == mode, "file mode differs")
        data = source.read(limit + 1)
    require(len(data) <= limit, "file exceeds the size limit")
    return data


def check_acl(path, timeout=35):
    listing = command(["/bin/ls", "-lde", str(path)], timeout=timeout).splitlines()
    require(len(listing) == 1, "path has an extended ACL")


def protected_directory(path, owner, mode=None):
    info = path.lstat()
    require(
        stat.S_ISDIR(info.st_mode) and (info.st_uid, info.st_gid) == owner,
        "directory ownership or type differs",
    )
    require(info.st_mode & 0o022 == 0, "directory is writable by another user")
    require(mode is None or stat.S_IMODE(info.st_mode) == mode, "directory mode differs")
    check_acl(path)


def canonical_path(path):
    require(path.is_absolute() and path.resolve(strict=True) == path, "path is not canonical")
    return path


def verify_codesign(path, app_identifier, hardened=False, timeout=35):
    requirement = (
        f'anchor apple generic and identifier "{app_identifier}" '
        f'and certificate leaf[subject.OU] = "{TEAM}"'
    )
    command(["/usr/bin/codesign", "--verify", "--strict", "-R", "=" + requirement, str(path)], timeout=timeout)
    if hardened:
        result = subprocess.run(
            ["/usr/bin/codesign", "-dv", "--verbose=4", str(path)],
            check=True,
            timeout=10,
            capture_output=True,
        )
        require(b"(runtime)" in result.stderr, "bundled CLI lacks Hardened Runtime")


def pinned_root(pem):
    """Null keeps platform trust. A string must be one self-signed CA certificate."""
    if pem is None:
        return None
    match = PEM.fullmatch(pem) if isinstance(pem, str) and len(pem) <= 8192 else None
    require(match is not None, "the pinned server root must be one PEM certificate")
    try:
        der = base64.b64decode(match.group(1).replace("\n", ""), validate=True)
        text = subprocess.run(
            ["/usr/bin/openssl", "x509", "-noout", "-text"],
            input=pem.encode(),
            check=True,
            timeout=10,
            capture_output=True,
        ).stdout.decode()
    except (ValueError, subprocess.CalledProcessError):
        raise ValidationError("the pinned server root is not a readable certificate") from None
    names = [re.findall(rf"(?m)^\s*{field}: (.*)$", text) for field in ("Issuer", "Subject")]
    require(
        re.search(r"Basic Constraints:(?: critical)?\n\s*CA:TRUE", text) is not None
        and len(names[0]) == 1
        and names[0] == names[1],
        "the pinned server root is not a self-signed CA",
    )
    return hashlib.sha256(der).hexdigest()


def validate_provisioning_envelope(config):
    """Validate the shared top-level Mac provisioning fields and return the pinned CA SHA-256."""
    require(
        object_fields(
            config,
            ("origin", "installation", "ca_pem", "grants"),
            ("cli_installation", "project_id"),
        ),
        "unexpected machine provisioning fields",
    )
    require(config["origin"] == ORIGIN, "expected the pinned HTTPS origin")
    server_root = pinned_root(config["ca_pem"])
    installation = config["installation"]
    require(
        object_fields(installation, ("server_id", "incarnation"))
        and all(valid_uuid(value) for value in installation.values()),
        "invalid server installation",
    )
    return server_root


def fsync_dir(path):
    fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)
