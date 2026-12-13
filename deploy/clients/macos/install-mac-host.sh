#!/bin/sh
set -eu
PATH=/usr/bin:/bin
export PATH
exec /usr/bin/python3 -I -B - "${0%/*}" "$@" <<'PY'
import argparse
import base64
import hashlib
import json
import os
import pathlib
import plistlib
import pwd
import re
import stat
import subprocess
import sys
import uuid

ORIGIN = "https://checklist.nalgrove.home.arpa:8443"
CLI = "/Library/ChecklistMachine/checklist"
BUNDLE = "/Applications/Checklist.app"
TEAM = "M97PTQ2G59"
LABEL = "com.checklist.mac-supervisor"
LOG = "/Library/ChecklistMachine/supervisor.log"
CONFIG_LIMIT = 64 * 1024
PEM = re.compile(r"-----BEGIN CERTIFICATE-----\n((?:[A-Za-z0-9+/]{1,64}={0,2}\n)+)-----END CERTIFICATE-----\n?")


class Refused(Exception):
    pass


def require(condition, reason):
    if not condition:
        raise Refused(reason)


def unique(pairs):
    output = dict(pairs)
    require(len(output) == len(pairs), "duplicate JSON key")
    return output


def read_file(path, limit, owner=None, mode=None):
    with os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), "rb") as source:
        info = os.fstat(source.fileno())
        require(stat.S_ISREG(info.st_mode) and info.st_nlink == 1, "unexpected file type or hard link")
        require(owner is None or (info.st_uid, info.st_gid) == owner, "file ownership differs")
        require(mode is None or stat.S_IMODE(info.st_mode) == mode, "file mode differs")
        data = source.read(limit + 1)
    require(len(data) <= limit, "file exceeds the size limit")
    return data


def command(args, **kwargs):
    return subprocess.run(args, check=True, timeout=35, stdin=subprocess.DEVNULL,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE, **kwargs).stdout


def protected_directory(path, owner, mode=None):
    info = path.lstat()
    require(stat.S_ISDIR(info.st_mode) and (info.st_uid, info.st_gid) == owner,
            "directory ownership or type differs")
    require(info.st_mode & 0o022 == 0, "directory is writable by another user")
    require(mode is None or stat.S_IMODE(info.st_mode) == mode, "directory mode differs")
    check_acl(path)


def check_acl(path):
    listing = command(["/bin/ls", "-lde", str(path)]).splitlines()
    require(len(listing) == 1, "path has an extended ACL")


def canonical(path):
    require(path.is_absolute() and path.resolve(strict=True) == path, "path is not canonical")
    return path


def signed(path, identifier, hardened=False):
    requirement = f'anchor apple generic and identifier "{identifier}" and certificate leaf[subject.OU] = "{TEAM}"'
    command(["/usr/bin/codesign", "--verify", "--strict", "-R", "=" + requirement, str(path)])
    if hardened:
        result = subprocess.run(["/usr/bin/codesign", "-dv", "--verbose=4", str(path)],
                                check=True, timeout=10, capture_output=True)
        require(b"(runtime)" in result.stderr, "bundled CLI lacks Hardened Runtime")


def object_fields(value, required, optional=()):
    return isinstance(value, dict) and set(required) <= value.keys() <= set(required) | set(optional)


def identifier(value):
    return isinstance(value, str) and bool(re.fullmatch(r"[0-9A-Za-z_.-]{1,160}", value))


def valid_uuid(value):
    return isinstance(value, str) and str(uuid.UUID(value)) == value and uuid.UUID(value).int != 0


def workspace_digest(ref, info):
    value = json.dumps(["checklist-cli-workspace-v1", ref, str(info.st_dev), str(info.st_ino)],
                       separators=(",", ":"))
    return hashlib.sha256(value.encode()).hexdigest()


def check_grant(grant, user):
    fields = ("provider", "native_installation", "uid", "gid", "workspace_path", "workspace_id",
              "root_ref", "root_fingerprint", "roles", "capabilities")
    require(object_fields(grant, fields), "unexpected workspace grant fields")
    require(grant["provider"] in ("claude", "codex", "codex_cli", "claude_mac", "codex_mac", "gemini_mac"),
            "unknown Mac provider")
    account = grant["uid"], grant["gid"]
    require(all(type(part) is int for part in account) and account == user,
            "workspace grant uses a different account")
    require(valid_uuid(grant["native_installation"]), "invalid native installation")
    require(identifier(grant["workspace_id"]) and identifier(grant["root_ref"]),
            "workspace grant ID differs from its expected format")
    require(grant["roles"] == ["worker"] and grant["capabilities"] == ["full"],
            "expected the approved worker role and singleton full grant")
    path = canonical(pathlib.Path(grant["workspace_path"]))
    require(path.is_dir() and path != pathlib.Path("/"), "workspace root is not an eligible directory")
    if grant["provider"].endswith("_mac"):
        require(re.fullmatch(r"mac-[0-9a-f]{40}-[0-9A-Za-z_.-]+", grant["root_ref"]), "missing client build pin")
        protected_directory(path, user, 0o700)
    require(grant["root_fingerprint"] == workspace_digest(grant["root_ref"], path.stat()),
            "workspace fingerprint differs from the local directory")
    return grant["provider"], grant["workspace_path"]


def pinned_root(pem):
    """Null keeps platform trust. A string must be one self-signed CA certificate: the only root the daemon trusts."""
    if pem is None:
        return None
    match = PEM.fullmatch(pem) if isinstance(pem, str) and len(pem) <= 8192 else None
    require(match is not None, "the pinned server root must be one PEM certificate")
    try:
        der = base64.b64decode(match.group(1).replace("\n", ""), validate=True)
        text = subprocess.run(["/usr/bin/openssl", "x509", "-noout", "-text"], input=pem.encode(), check=True,
                              timeout=10, capture_output=True).stdout.decode()
    except (ValueError, subprocess.CalledProcessError):
        raise Refused("the pinned server root is not a readable certificate") from None
    names = [re.findall(rf"(?m)^\s*{field}: (.*)$", text) for field in ("Issuer", "Subject")]
    require(re.search(r"Basic Constraints:(?: critical)?\n\s*CA:TRUE", text) is not None and
            len(names[0]) == 1 and names[0] == names[1], "the pinned server root is not a self-signed CA")
    return hashlib.sha256(der).hexdigest()


def provisioning_replacement(machine, config, owner):
    """Replace the provisioning only to change the pinned root, and only before any pairing attempt."""
    current = json.loads(read_file(machine / "config.json", CONFIG_LIMIT, owner, 0o600), object_pairs_hook=unique)
    incoming = json.loads(config)
    same = [{key: value for key, value in item.items() if key != "ca_pem"} for item in (current, incoming)]
    require(same[0] == same[1], "a provisioning replacement may change only the pinned server root")
    for name in ("credentials.json", "pairing-pending.json"):
        require(not os.path.lexists(machine / name), "the machine has pairing state, so its provisioning stays fixed")


def provisioning(path, user):
    config = json.loads(read_file(path, CONFIG_LIMIT), object_pairs_hook=unique)
    require(object_fields(config, ("origin", "installation", "ca_pem", "grants"), ("cli_installation", "project_id")),
            "unexpected machine provisioning fields")
    require(config["origin"] == ORIGIN, "expected the pinned HTTPS origin")
    server_root = pinned_root(config["ca_pem"])
    installation = config["installation"]
    require(object_fields(installation, ("server_id", "incarnation")) and
            all(valid_uuid(value) for value in installation.values()), "invalid server installation")
    grants = config["grants"]
    require(isinstance(grants, list) and 1 <= len(grants) <= 32, "expected one to 32 approved workspace grants")
    bindings = [check_grant(grant, user) for grant in grants]
    require(len(set(bindings)) == len(bindings), "duplicate Mac workspace grant")
    desktop = any(provider != "codex_cli" for provider, _ in bindings)
    require(not desktop or valid_uuid(config.get("project_id")), "desktop grants need an exact project pin")
    for key in ("root_ref", "workspace_id"):
        require(len({grant[key] for grant in grants}) == len(grants), "workspace grant IDs and root refs must be distinct")
    cli = [item["native_installation"] for item in grants if item["provider"] == "codex_cli"]
    selected = config.get("cli_installation")
    require(cli == ([] if selected is None else [selected]), "Codex exec requires one exact launch grant")
    return json.dumps(config, sort_keys=True, separators=(",", ":")).encode() + b"\n", selected, server_root


def check_destination(path, data, owner, mode, limit, replace=False):
    """Return whether to publish. A protected product file may be replaced in place."""
    try:
        path.lstat()
    except FileNotFoundError:
        return True
    check_acl(path)
    existing = read_file(path, limit, owner, mode)
    require(replace or existing == data, f"destination differs at {path}")
    return existing != data


def check_log(path, owner):
    """Return whether to create the daemon log: root-owned, readable by the owner account's group."""
    try:
        info = path.lstat()
    except FileNotFoundError:
        return True
    require(stat.S_ISREG(info.st_mode) and info.st_nlink == 1 and (info.st_uid, info.st_gid) == owner
            and stat.S_IMODE(info.st_mode) == 0o640, f"supervisor log differs at {path}")
    check_acl(path)
    return False


def create_log(path, owner):
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW | os.O_APPEND, 0o640)
    try:
        os.fchown(fd, *owner)
        os.fchmod(fd, 0o640)
    finally:
        os.close(fd)


def service_loaded():
    loaded = subprocess.run(["/bin/launchctl", "print", "system/" + LABEL],
                            stdin=subprocess.DEVNULL, capture_output=True, timeout=10)
    require(loaded.returncode in (0, 113), "launchd service state is unknown")
    return loaded.returncode == 0


def stop_service():
    """Unload the running supervisor so the upgrade can replace it and take its lease."""
    command(["/bin/launchctl", "bootout", "system/" + LABEL])
    for _ in range(100):
        if not service_loaded():
            return
        subprocess.run(["/bin/sleep", "0.25"], check=True, timeout=5)
    raise Refused("the previous supervisor did not stop")


def protected_state(path, owner):
    try:
        info = path.lstat()
    except FileNotFoundError:
        return
    require(stat.S_ISREG(info.st_mode) and info.st_nlink == 1 and (info.st_uid, info.st_gid) == owner
            and stat.S_IMODE(info.st_mode) == 0o600, f"protected state differs at {path}")
    check_acl(path)


def publish(path, data, mode, verify=None):
    stage = path.with_name(f".{path.name}.checklist-install")
    fd = os.open(stage, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, mode)
    with os.fdopen(fd, "wb") as output:
        os.fchmod(output.fileno(), mode)
        output.write(data)
        output.flush()
        os.fsync(output.fileno())
    if verify is not None:
        verify(stage)
    os.replace(stage, path)
    fd = os.open(path.parent, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def record_computer_id(bundle, home, user):
    signer = canonical(bundle / "Contents/MacOS/ChecklistApp")
    signed(signer, "org.checklist.app", hardened=True)
    try:
        result = command([str(signer), "--record-local-computer-id"], user=user[0], group=user[1],
                         extra_groups=[], env={"PATH": "/usr/bin:/bin", "HOME": str(home)})
    except subprocess.CalledProcessError:
        raise Refused("signed Checklist app could not record its local computer identity") from None
    computer_id = result.decode("ascii").removesuffix("\n")
    require(valid_uuid(computer_id), "signed app returned an invalid computer identity")
    return json.dumps(computer_id).encode("ascii") + b"\n"


# The nonroot interpreter handles the user's config and has no access to machine state.
CLIENT = r'''
import hashlib, json, os, pathlib, re, stat, sys, tomllib

home, action, origin, cli, bundle, claude_template, codex_template, expected = sys.argv[1:]
home = pathlib.Path(home)
args = ["--server", origin, "mcp", "--supervised", "--tool-timeout-secs", "60"]
legacy = bundle + "/Contents/MacOS/checklist"
claude_entry = {"command": cli, "args": args}
codex_entry = dict(claude_entry, tool_timeout_sec=60)
# Claude Code reads its user-level servers from ~/.claude.json, a large file that it rewrites itself.
claude_code_entry = {"type": "stdio", "command": cli, "args": args, "env": {}}
user_config = home / ".claude.json"
LIMIT = 2 * 1024 * 1024
USER_LIMIT = 16 * 1024 * 1024

def validate(ok, label):
    if not ok:
        raise SystemExit(label)

def unique(pairs):
    data = dict(pairs)
    validate(len(data) == len(pairs), "duplicate JSON key")
    return data

def before(path, limit=LIMIT):
    for folder in path.parent.parents:
        if folder == home.parent:
            break
        owned(folder, True)
    owned(path.parent, True)
    if not path.exists() and not path.is_symlink():
        return None
    owned(path, False)
    with path.open("rb") as source:
        data = source.read(limit + 1)
    validate(len(data) <= limit, "config exceeds its limit")
    return data

def owned(path, directory):
    info = path.lstat()
    expected = stat.S_ISDIR(info.st_mode) if directory else stat.S_ISREG(info.st_mode) and info.st_nlink == 1
    validate(expected and info.st_uid == os.getuid() and info.st_mode & 0o022 == 0,
             "unprotected client config path")

def allowed(entry, codex):
    if not isinstance(entry, dict):
        return False
    entry = dict(entry)
    if codex and "tool_timeout_sec" in entry and entry.pop("tool_timeout_sec") != 60:
        return False
    if not codex and entry.get("type", "stdio") == "stdio" and entry.get("env", {}) == {}:
        entry.pop("type", None)
        entry.pop("env", None)
    return (entry == {"command": cli, "args": args} or
            entry == {"command": legacy, "args": args} or
            entry in ({"command": legacy}, {"command": legacy, "args": ["mcp"]},
                      {"command": legacy, "args": ["--server", origin, "mcp"]}))

def json_config(path, entry, limit):
    old = before(path, limit)
    config = json.loads(old or b"{}", object_pairs_hook=unique)
    validate(isinstance(config, dict), "Claude config must be an object")
    entries = config.setdefault("mcpServers", {})
    validate(isinstance(entries, dict), "Claude mcpServers must be an object")
    previous = entries.get("checklist")
    validate("checklist" not in entries or allowed(previous, False), "unexpected Claude Checklist entry")
    if previous == entry:
        return old, old, previous
    entries["checklist"] = entry
    ending = "" if old and not old.endswith(b"\n") else "\n"
    return old, (json.dumps(config, indent=2, ensure_ascii=False, allow_nan=False) + ending).encode(), previous

def claude(path):
    return json_config(path, claude_entry, LIMIT)

def claude_code(path):
    return json_config(path, claude_code_entry, USER_LIMIT)

def mode_of(path, old):
    # ~/.claude.json keeps its mode (before() refused group or other write); the other files are 0600.
    return stat.S_IMODE(path.lstat().st_mode) if path == user_config and old is not None else 0o600

HEADER = re.compile(r"(?m)^\[mcp_servers\.checklist\][ \t]*(?:#[^\n]*)?$")
TABLE = re.compile(r"(?m)^[ \t]*\[")
TAIL = re.compile(r"(?m)(?:^[ \t]*(?:#[^\r\n]*)?\r?\n)+\Z")

def codex(path):
    old = before(path)
    original = (old or b"").decode()
    parsed = tomllib.loads(original)
    entries = parsed.setdefault("mcp_servers", {})
    validate(isinstance(entries, dict), "Codex mcp_servers must be a table")
    previous = entries.get("checklist")
    if "checklist" in entries:
        validate(allowed(entries["checklist"], True), "unexpected Codex Checklist entry")
        headers = list(HEADER.finditer(original))
        validate(len(headers) == 1, "Codex Checklist entry needs one standalone table")
        header = headers[0]
        next_table = TABLE.search(original, header.end())
        end = next_table.start() if next_table else len(original)
        trailing = TAIL.search(original[header.end():end])
        if trailing is not None:
            end = header.end() + trailing.start()
        validate(tomllib.loads(original[header.start():end]) == {"mcp_servers": {"checklist": entries["checklist"]}},
                 "ambiguous Codex Checklist table")
        if previous == codex_entry:
            return old, old, previous
        result = original[:header.start()] + codex_template.rstrip() + "\n\n" + original[end:]
    else:
        result = original.rstrip("\n") + "\n\n" + codex_template
    entries["checklist"] = codex_entry
    validate(tomllib.loads(result) == parsed, "other Codex configuration would change")
    return old, result.encode(), previous

def stage_path(path):
    return path.with_name("." + path.name + ".checklist-install")

def rollback(path, previous):
    backup = path.with_name("." + path.name + ".checklist-previous.json")
    data = (json.dumps(previous, sort_keys=True) + "\n").encode()
    existing = before(backup)
    validate(existing is None or (existing == data and stat.S_IMODE(backup.stat().st_mode) == 0o600),
             "existing Checklist rollback record differs")
    return backup, data, existing

def update(path, old, data):
    validate(before(path, USER_LIMIT if path == user_config else LIMIT) == old,
             "client config changed during installation")
    mode = mode_of(path, old)
    stage = stage_path(path)
    fd = os.open(stage, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
    os.fchmod(fd, mode)
    with os.fdopen(fd, "wb") as target:
        target.write(data)
        target.flush()
        os.fsync(target.fileno())
    os.replace(stage, path)

def plan(changes):
    paths = []
    fingerprints = []
    immutable = stat.UF_IMMUTABLE | stat.SF_IMMUTABLE | stat.UF_APPEND | stat.SF_APPEND
    for path, old, new, previous in changes:
        # Claude Code rewrites ~/.claude.json often, so its preflight bytes are not pinned: a rewrite while the
        # supervisor is stopped must not leave it down. update() still re-checks it against the fresh read.
        pinned = old is not None and path != user_config
        fingerprints.append(hashlib.sha256(old).hexdigest() if pinned else None)
        if old == new:
            continue
        validate(os.access(path.parent, os.W_OK | os.X_OK) and path.parent.stat().st_flags & immutable == 0,
                 "client configuration directory is not writable")
        validate(old is None or path.stat().st_flags & immutable == 0, "client configuration is immutable")
        backup, _, existing = rollback(path, previous)
        for output in ([backup, path] if existing is None else [path]):
            stage = stage_path(output)
            validate(not stage.exists() and not stage.is_symlink(), "previous client staging path exists")
            mode = "%04o" % mode_of(output, old if output == path else None)
            paths += [[mode, str(stage)], [mode, str(output)]]
    return paths, fingerprints

try:
    validate(json.loads(claude_template, object_pairs_hook=unique) == {"checklist": claude_entry},
             "unexpected Claude MCP template")
    validate(tomllib.loads(codex_template) == {"mcp_servers": {"checklist": codex_entry}},
             "unexpected Codex MCP template")
    candidates = [(home / "Library/Application Support/Claude/claude_desktop_config.json", claude),
                  (home / ".codex/config.toml", codex),
                  (user_config, claude_code)]
    changes = [(path, *make(path)) for path, make in candidates]
    paths, fingerprints = plan(changes)
    if action == "write":
        validate(fingerprints == json.loads(expected), "client configuration changed after preflight")
        for path, old, new, previous in changes:
            if old != new:
                backup, data, existing = rollback(path, previous)
                if existing is None:
                    update(backup, existing, data)
                update(path, old, new)
    else:
        print(json.dumps((paths, fingerprints)))
except (OSError, ValueError) as error:
    raise SystemExit(type(error).__name__ + " while checking client configuration")
'''


def client(home, user, interpreter, action, templates, expected="null"):
    as_user = dict(user=user[0], group=user[1], extra_groups=[]) if os.geteuid() == 0 else {}
    argv = [interpreter, "-I", "-B", "-c", CLIENT, str(home), action, ORIGIN, CLI, BUNDLE]
    return command(argv + templates + [expected], **as_user)


def environment(args):
    if args.test_prefix is not None:
        require(os.geteuid() != 0, "the test prefix is for unprivileged fixtures")
        prefix = canonical(args.test_prefix)
        user = os.getuid(), os.getgid()
        owner = user[0], prefix.lstat().st_gid
        protected_directory(prefix, owner, 0o700)
        return prefix, prefix / "client-home", user, owner
    running_as_root = os.geteuid() == 0
    require(args.dry_run or running_as_root, "installation requires the owner's one sudo invocation")
    uid = int(os.environ.get("SUDO_UID", "")) if running_as_root else os.getuid()
    account = pwd.getpwuid(uid)
    require(account.pw_uid > 0 and account.pw_gid > 0, "a nonroot Mac account is required")
    return pathlib.Path("/"), canonical(pathlib.Path(account.pw_dir)), (uid, account.pw_gid), (0, 0)


def main(args):
    prefix, home, user, owner = environment(args)
    dry = args.dry_run
    fixture = args.test_prefix is not None
    root = prefix / "Library"
    daemon = root / "LaunchDaemons" / f"{LABEL}.plist"
    machine = root / "ChecklistMachine"
    computer_id = machine / "computer-id.json"
    bundle = canonical(prefix / BUNDLE.lstrip("/"))
    require(args.candidate_cli is None or (dry and not fixture), "candidate CLI is only for a live dry run")
    executable = canonical(args.candidate_cli or (bundle / "Contents/MacOS/checklist"))
    require(re.fullmatch(r"[0-9a-f]{64}", args.cli_sha256), "expected the reviewed CLI SHA-256")
    signed(executable, "org.checklist.app.cli", hardened=True)
    signed(bundle, "org.checklist.app", hardened=not fixture)
    binary = read_file(executable, 128 * 1024 * 1024)
    require(hashlib.sha256(binary).hexdigest() == args.cli_sha256, "installed CLI digest differs")
    require(fixture or CLI.encode() in binary, "installed CLI does not support the protected supervisor path")
    config, cli, server_root = provisioning(args.provision, user)
    require((args.codex_binary is None) == (cli is None), "supply the pinned Codex binary for the exec grant")
    protected_directory(root, owner)
    protected_directory(daemon.parent, owner)
    create_machine = not machine.exists() and not machine.is_symlink()
    if not create_machine:
        protected_directory(machine, owner, 0o755)
        for name in ("lease", "attestor.pkcs8", "credentials.json", "pairing-pending.json", computer_id.name):
            protected_state(machine / name, owner)
    require(not args.replace_provisioning or not create_machine, "there is no installed provisioning to replace")
    if args.replace_provisioning:
        provisioning_replacement(machine, config, owner)
    templates = canonical(pathlib.Path(args.templates).absolute())
    launchd = plistlib.loads(read_file(templates / (LABEL + ".plist"), 8192))
    require(launchd == {"Label": LABEL, "ProgramArguments": [CLI, "--server", ORIGIN, "mac-supervisor"],
                        "Disabled": False, "RunAtLoad": True, "KeepAlive": False,
                        "UserName": "root", "GroupName": "wheel", "StandardErrorPath": LOG,
                        "StandardOutPath": LOG}, "unexpected supervisor launchd template")
    log = prefix / LOG.lstrip("/")
    log_owner = owner[0], user[1]
    # (path, data, mode, verify, read limit for an existing copy, replaceable in place)
    entries = [(machine / "checklist", binary, 0o755, lambda p: signed(p, "org.checklist.app.cli", True),
                128 * 1024 * 1024, True),
               (machine / "config.json", config, 0o600, None, CONFIG_LIMIT, args.replace_provisioning)]
    if cli is not None:
        codex = canonical(args.codex_binary)
        data = read_file(codex, 256 * 1024 * 1024)
        require(hashlib.sha256(data).hexdigest() ==
                "c1b28ffe0db1902e6b4e0c8c7df8c028cd0f4509e248ed13e0008bd3923df6f2", "Codex exec binary digest differs")
        entries.append((machine / "codex", data, 0o755, None, len(data), False))
    entries.append((daemon, plistlib.dumps(launchd), 0o644, None, 8192, True))
    pending = [(p, d, m, v) for p, d, m, v, limit, replace in entries
               if check_destination(p, d, owner, m, limit, replace)]
    planned = [(p, m) for p, _, m, _ in pending]
    new_log = create_machine or check_log(log, log_owner)
    if not fixture and not computer_id.exists():
        planned.append((computer_id, 0o600))
    for path, _ in planned:
        stage = path.with_name(f".{path.name}.checklist-install")
        require(not stage.exists() and not stage.is_symlink(), "previous installation staging path exists")
    client_templates = [read_file(templates / name, 8192).decode() for name in
                        ("claude-desktop.checklist.json", "codex.checklist.toml")]
    client_paths, client_pins = json.loads(client(home, user, args.client_python, "plan", client_templates))
    if create_machine:
        print("0755", machine, flush=True)
    for path, mode in planned:
        print(f"{mode:04o}", path.with_name(f".{path.name}.checklist-install"), flush=True)
        print(f"{mode:04o}", path, flush=True)
    if not fixture:
        for name in ("lease", ".pending-<uuid>", "attestor.pkcs8", "pairing.sock"):
            print("0600", machine / name, flush=True)
    if new_log:
        print("0640", log, flush=True)
    for mode, path in client_paths:
        print(mode, path, flush=True)
    if dry:
        return
    new_computer_id = None
    if not fixture:
        if service_loaded():
            stop_service()
    if args.replace_provisioning:
        # The old supervisor could pair until it stopped, so check its state again before the write.
        provisioning_replacement(machine, config, owner)
    if not fixture:
        identity = record_computer_id(bundle, home, user)
        if check_destination(computer_id, identity, owner, 0o600, len(identity)):
            new_computer_id = identity
    if create_machine:
        machine.mkdir(mode=0o755)
        machine.chmod(0o755)
    if new_computer_id is not None:
        publish(computer_id, new_computer_id, 0o600)
    for path, data, mode, verify in pending:
        if path != daemon:
            publish(path, data, mode, verify)
    if not fixture:
        fingerprint = command([str(machine / "checklist"), "--server", ORIGIN,
                               "mac-supervisor", "--initialize"], env={"PATH": "/usr/bin:/bin"})
        require(re.fullmatch(rb"[0-9a-f]{64}\n", fingerprint), "supervisor did not return its public fingerprint")
        print("Machine attestor SHA-256", fingerprint.decode().strip(), flush=True)
        print("Installed provisioning SHA-256", hashlib.sha256(config).hexdigest(), flush=True)
        print("Pinned server root SHA-256", server_root or "none (platform trust)", flush=True)
    client(home, user, args.client_python, "write", client_templates, json.dumps(client_pins))
    if new_log:
        create_log(log, log_owner)
    for path, data, mode, verify in pending:
        if path == daemon:
            publish(path, data, mode, verify)
    if not fixture:
        command(["/bin/launchctl", "enable", "system/" + LABEL])
        command(["/bin/launchctl", "bootstrap", "system", str(daemon)])


parser = argparse.ArgumentParser(description="Install the Checklist Mac supervisor and MCP entries")
parser.add_argument("templates", help=argparse.SUPPRESS)
parser.add_argument("--dry-run", action="store_true")
parser.add_argument("--test-prefix", type=pathlib.Path)
parser.add_argument("--candidate-cli", type=pathlib.Path)
parser.add_argument("--provision", type=pathlib.Path, required=True)
parser.add_argument("--cli-sha256", required=True)
parser.add_argument("--client-python", default="/opt/homebrew/bin/python3")
parser.add_argument("--codex-binary", type=pathlib.Path)
parser.add_argument("--replace-provisioning", action="store_true",
                    help="replace an unpaired machine's provisioning; only ca_pem may change")
try:
    os.umask(0o077)
    main(parser.parse_args())
except Refused as error:
    raise SystemExit(f"Mac host installation refused. {error}")
except subprocess.CalledProcessError as error:
    if error.cmd[0] in ("/bin/ls", "/usr/bin/codesign", "/bin/launchctl"):
        raise SystemExit(f"Mac host installation refused. {error.cmd[0]} exited {error.returncode}.")
    details = error.stderr.decode(errors="replace").strip()
    if re.fullmatch(r"[A-Za-z0-9_ .]{1,120}", details):
        raise SystemExit(f"Mac host installation refused. {details}")
    raise SystemExit("Mac host installation refused. Client configuration preflight failed.")
except (OSError, ValueError, TypeError, KeyError, subprocess.TimeoutExpired) as error:
    raise SystemExit(f"Mac host installation refused. {type(error).__name__}.")
PY
