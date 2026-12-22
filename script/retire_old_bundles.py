#!/usr/bin/env python3
"""Move unused Checklist rollback and qualification bundles to the Trash."""
import argparse
import ctypes
from datetime import datetime, timezone
import fcntl
import hashlib
from itertools import chain
import json
import math
import os
from pathlib import Path
import re
import shlex
import stat
import subprocess
import sys
import time
import uuid

import publication_lock as publication
from publication_lock import inherited_fd, publication_lock


REPO = Path(__file__).resolve().parents[1]
TRASH_IDENTITY_PREFIX = 'checklist-trash-identities='
TRASH_SCRIPT = """ObjC.import('Foundation');
function sameIdentity(manager, path, identity) {
    const attributes = manager.attributesOfItemAtPathError(path, Ref());
    return !attributes.isNil()
        && ObjC.unwrap(attributes.objectForKey($.NSFileSystemNumber).stringValue) === identity[0]
        && ObjC.unwrap(attributes.objectForKey($.NSFileSystemFileNumber).stringValue) === identity[1];
}
function run(argv) {
    const prefix = 'checklist-trash-identities=';
    const identities = argv[0].startsWith(prefix) ? JSON.parse(argv.shift().slice(prefix.length)) : null;
    const manager = $.NSFileManager.defaultManager;
    const output = $.NSFileHandle.fileHandleWithStandardOutput;
    for (let index = 0; index < argv.length; index++) {
        const path = argv[index];
        const identity = identities && identities[index];
        const destination = Ref(), error = Ref();
        const source = $.NSURL.fileURLWithPath(path);
        const receipt = {path: path};
        if (identity && !sameIdentity(manager, path, identity))
            receipt.error = 'Staged Trash item identity changed or is unavailable; retained: ' + path;
        else if (manager.trashItemAtURLResultingItemURLError(source, destination, error))
            receipt.destination = ObjC.unwrap(destination[0].path);
        else
            receipt.error = ObjC.unwrap(error[0].localizedDescription);
        output.writeData($(JSON.stringify(receipt) + String.fromCharCode(10)).dataUsingEncoding($.NSUTF8StringEncoding));
    }
}
"""


def executable_paths():
    library = ctypes.CDLL('/usr/lib/libproc.dylib')
    library.proc_pidpath.argtypes = [ctypes.c_int, ctypes.c_void_p, ctypes.c_uint32]
    library.proc_pidpath.restype = ctypes.c_int
    for line in subprocess.check_output(['/bin/ps', '-axo', 'pid='], text=True).splitlines():
        buffer = ctypes.create_string_buffer(4096)
        if library.proc_pidpath(int(line.strip()), buffer, len(buffer)) > 0:
            yield Path(os.fsdecode(buffer.value)).resolve()


def application_path(value, applications):
    path = Path(value).expanduser().absolute()
    if path.parent.resolve() != applications:
        raise ValueError('Bundle must be directly in the applications folder: ' + str(path))
    return applications / path.name


def previous_timestamp(bundle):
    match = re.fullmatch(r'\.Checklist-previous-(\d{8}T\d{6}Z)-\d+\.app', bundle.name)
    return match.group(1) if match else None


def latest_previous(build_root):
    records = list(build_root.rglob('last-install.json'))
    if not records: raise ValueError('No last-install.json found under ' + str(build_root))
    record = max(records, key=lambda path: (path.stat().st_mtime_ns, str(path)))
    payload = json.loads(record.read_text())
    if not isinstance(payload, dict) or 'previous_bundle' not in payload:
        raise ValueError('Missing previous_bundle in ' + str(record))
    value = payload['previous_bundle']
    if value is not None and (not isinstance(value, str) or not value):
        raise ValueError('Invalid previous_bundle in ' + str(record))
    return value, record


def bundle_stamp(metadata):
    return (*metadata_stamp(metadata), getattr(metadata, 'st_birthtime_ns', None))


def bundle_inventory(bundle):
    entries = {}

    def visit(name, relative, parent_fd=None):
        identity = bundle_stamp(os.stat(name, dir_fd=parent_fd, follow_symlinks=False))
        entries[relative] = identity
        if stat.S_ISDIR(identity[2]):
            descriptor = os.open(name, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=parent_fd)
            try:
                if bundle_stamp(os.fstat(descriptor)) != identity:
                    raise ValueError('bundle changed during inspection: ' + str(bundle / relative))
                with os.scandir(descriptor) as children:
                    for child in children:
                        visit(child.name, relative / child.name, descriptor)
                if bundle_stamp(os.stat(name, dir_fd=parent_fd, follow_symlinks=False)) != identity:
                    raise ValueError('bundle changed during inspection: ' + str(bundle / relative))
            finally:
                os.close(descriptor)

    visit(bundle, Path('.'))
    return entries


def fixture_trash():
    """The temporary Trash folder that a test names, or None for the real Trash."""
    folder = os.environ.get('CHECKLIST_TRASH_DIR')
    if folder == '':
        raise ValueError('CHECKLIST_TRASH_DIR must name a temporary Trash folder.')
    return None if folder is None else Path(folder).expanduser().resolve()


def trash(bundle, *, identity=None):
    destination = fixture_trash()
    if destination is not None:
        destination.mkdir(parents=True, exist_ok=True)
        destination = destination / (bundle.stem + '-' + uuid.uuid4().hex + bundle.suffix)
        if identity is not None:
            current = bundle.lstat()
            if (current.st_dev, current.st_ino) != tuple(identity):
                raise ValueError('Staged Trash item identity changed; retained: ' + str(bundle))
        bundle.rename(destination)
        return destination
    return native_trash(bundle, identity=identity)


def native_trash(bundle, *, identity=None):
    identities = {bundle: identity} if identity is not None else None
    destination = native_trash_many([bundle], identities=identities)[bundle]
    if isinstance(destination, Exception):
        raise destination
    return destination


def native_trash_many(paths, *, identities=None):
    """One native Trash process; retain successful receipts even on partial failure."""
    arguments = list(map(str, paths))
    if identities:
        expected = [list(map(str, identities[path])) if path in identities else None for path in paths]
        arguments.insert(0, TRASH_IDENTITY_PREFIX + json.dumps(expected, separators=(',', ':')))
    try:
        result = subprocess.run(['/usr/bin/osascript', '-l', 'JavaScript', '-e', TRASH_SCRIPT, *arguments],
                                capture_output=True, timeout=45)
        stdout = result.stdout
        detail = os.fsdecode(result.stderr).strip()
    except subprocess.TimeoutExpired as error:
        stdout = error.stdout or b''
        detail = 'Trash timed out: ' + os.fsdecode(error.stderr or b'').strip()

    # The Foundation host writes each JSON object as soon as the move finishes.
    # Complete earlier objects remain usable if the host exits mid-record.
    output = os.fsdecode(stdout)
    expected = {str(path): path for path in paths}
    decoder = json.JSONDecoder()
    whitespace = re.compile(r'\s*')
    results = {}
    end = 0
    while (start := whitespace.match(output, end).end()) < len(output):
        try:
            receipt, end = decoder.raw_decode(output, start)
        except ValueError:
            break
        if not isinstance(receipt, dict) or not isinstance(receipt.get('path'), str):
            continue
        path = expected.get(receipt['path'])
        if path is None:
            continue
        destination = receipt.get('destination')
        if path in results:
            results[path] = ValueError('Native Trash returned duplicate receipts for ' + str(path))
        elif isinstance(destination, str) and os.path.isabs(destination):
            results[path] = Path(destination)
        else:
            results[path] = ValueError(receipt.get('error') or 'Native Trash returned an invalid destination')
    for path in paths:
        if path not in results:
            results[path] = ValueError('Trash move unconfirmed for ' + str(path) + ': ' +
                                       (detail or 'native Trash returned no complete matching receipt'))
    return results


class TrashMover:
    """Prepare same-volume Trash paths before validation and rename in process."""

    def __init__(self):
        self.test_directory = fixture_trash()
        self.directories = {}
        self.rename = ctypes.CDLL(None, use_errno=True).renamex_np
        self.rename.argtypes = [ctypes.c_char_p, ctypes.c_char_p, ctypes.c_uint]
        self.rename.restype = ctypes.c_int

    def directory(self, path, directory, *, create=True):
        if self.test_directory is not None:
            self.test_directory.mkdir(parents=True, exist_ok=True)
            return self.test_directory

        # Use the system Trash lookup so external volumes use their own Trash.
        # Resolve the destination before observing whether the move is safe.
        ctypes.CDLL('/System/Library/Frameworks/Foundation.framework/Foundation')
        objc = ctypes.CDLL('/usr/lib/libobjc.A.dylib')
        pointer = ctypes.c_void_p
        objc.objc_getClass.argtypes = objc.sel_registerName.argtypes = [ctypes.c_char_p]
        objc.objc_getClass.restype = objc.sel_registerName.restype = pointer

        def message(receiver, selector, result, *arguments):
            types, values = zip(*arguments) if arguments else ((), ())
            send = ctypes.CFUNCTYPE(result, pointer, pointer, *types)(('objc_msgSend', objc))
            return send(receiver, objc.sel_registerName(selector), *values)

        pool_class = objc.objc_getClass(b'NSAutoreleasePool')
        pool = message(message(pool_class, b'alloc', pointer), b'init', pointer)
        try:
            url = message(objc.objc_getClass(b'NSURL'),
                          b'fileURLWithFileSystemRepresentation:isDirectory:relativeToURL:', pointer,
                          (ctypes.c_char_p, os.fsencode(path)), (ctypes.c_bool, directory), (pointer, None))
            manager = message(objc.objc_getClass(b'NSFileManager'), b'defaultManager', pointer)
            trash = message(manager, b'URLForDirectory:inDomain:appropriateForURL:create:error:', pointer,
                            (ctypes.c_ulong, 102), (ctypes.c_ulong, 1),  # NSTrashDirectory, NSUserDomainMask
                            (pointer, url), (ctypes.c_bool, create), (pointer, None))
            if not trash:
                raise OSError('could not locate Trash for ' + str(path))
            location = message(trash, b'fileSystemRepresentation', ctypes.c_char_p)
            if not location:
                raise OSError('Trash has no filesystem path for ' + str(path))
            return Path(os.fsdecode(location)).resolve()
        finally:
            message(pool, b'drain', None)

    def prepare(self, path, entry, *, name=None):
        device, _, mode = entry[:3]
        if device not in self.directories:
            directory = self.directory(path, stat.S_ISDIR(mode))
            if directory.stat().st_dev != device:
                raise ValueError('Trash is on a different volume; retained: ' + str(path))
            self.directories[device] = directory
        if name is None:
            name = f'{path.stem}-{uuid.uuid4().hex}{path.suffix}'
        if len(os.fsencode(name)) > 255:
            name = uuid.uuid4().hex
        return self.directories[device] / name

    def rename_exclusive(self, source, destination):
        # RENAME_EXCL | RENAME_NOFOLLOW_ANY. Neither replace a name nor follow
        # a substituted path component.
        if self.rename(os.fsencode(source), os.fsencode(destination), 0x04 | 0x10):
            error = ctypes.get_errno()
            raise OSError(error, os.strerror(error), str(source), None, str(destination))

    def move(self, source, destination):
        self.rename_exclusive(source, destination)
        return destination


class ProcessSnapshot(list):
    """Resolved path hints plus the file identities from the same process scan."""

    def __init__(self, paths, identities=(), ambiguous_prefixes=()):
        # Keep path iteration for the build and slot tools' existing callers.
        super().__init__(paths)
        self.identities = frozenset(identities)
        self.ambiguous_prefixes = tuple(ambiguous_prefixes)


def lsof_records(output):
    """Yield one record per descriptor, preserving filename bytes and delimiters."""
    text = os.fsdecode(output)
    fields = text.split('\0') if '\0' in text else text.splitlines()
    pid = descriptor = device = inode = None
    names = []
    for field in chain(fields, ('p',)):
        # The NUL format also appends a newline between process/file sets.
        field = field.removeprefix('\n')
        tag, value = field[:1], field[1:]
        if tag in ('p', 'f'):
            if device is not None or inode is not None or names:
                yield pid, descriptor, device, inode, names
            device = inode = None
            names = []
            if tag == 'p':
                pid, descriptor = value, None
            else:
                descriptor = value
        elif tag == 'D':
            device = value
        elif tag == 'i':
            inode = value
        elif tag == 'n' and value.startswith('/'):
            names.append(value)


# A missing identity leaves only the literal prefix before ambiguous display
# text. Preserve every possible match instead of guessing a decoded filename.
_AMBIGUOUS_LSOF_NAME = re.compile(r'[\\^?]|[^\x20-\x7e]')
# The whole warning for one SMB mount that refuses stat() to this user.
_UNREADABLE_SMB_MOUNT = re.compile(r"lsof: WARNING: can't stat\(\) smbfs file system (/.*)\n"
                                   r' {6}Output information may be incomplete\.\n'
                                   r' {6}assuming "dev=([0-9a-f]{1,8})" from mount table\n')

# What lsof 4.91 names a record when it stopped reading part of a process, or could
# not identify one open file. It says so only here: exit status 0, nothing on stderr.
# A file that closed, a process that ended or a revoked terminal is ordinary (CL-818).
_UNREAD_RECORD = re.compile(r'[\0\n]n((?:cwd\|rtd|FD|FILEPORT|region|thread) info error: [^\0\n]*'
                            r'|no more information(?=[\0\n])'
                            r'|vnode: (?!(?:FD|process) unavailable[\0\n])[^\0\n]*)')


def on_mount(root, mount, device):
    """Whether a mount holds this path, or is mounted inside it."""
    paths = [str(Path(path)).casefold() for path in (root, mount)]
    # A root renamed for this move keeps only its name. lsof prints the signed device number as unsigned.
    return (os.path.commonpath(paths) in paths
            or os.path.lexists(root) and root.lstat().st_dev & 0xffffffff == int(device, 16))


def inspection_complete(warnings, roots):
    """Whether lsof warned only about SMB mounts that hold none of these roots.

    lsof stats every mount for its own device table, used or not, and a Time
    Machine network drive refuses that stat (CL-815). Each record's path, device
    and inode come from the kernel, so files on other mounts are still reported.
    Any other text, an ambiguous mount name or a call without roots is incomplete.
    """
    text, roots = os.fsdecode(warnings), tuple(roots)
    mounts = _UNREADABLE_SMB_MOUNT.findall(text)
    if _UNREADABLE_SMB_MOUNT.sub('', text).strip() or (mounts and not roots):
        return False
    return not any(_AMBIGUOUS_LSOF_NAME.search(mount) or any(on_mount(root, mount, device) for root in roots)
                   for mount, device in mounts)


def open_file_records(roots):
    """Scan this user's processes once, refusing a scan that is incomplete for these roots."""
    result = subprocess.run(['/usr/sbin/lsof', '-nP', '-a', '-u', str(os.getuid()), '-F0pfDin'],
                            capture_output=True)
    unread = _UNREAD_RECORD.search(os.fsdecode(result.stdout))
    if result.returncode != 0 or unread or not inspection_complete(result.stderr, roots):
        problem = unread.group(1) if unread else os.fsdecode(result.stderr.strip())
        raise ValueError('process inspection incomplete: ' + problem)
    return lsof_records(result.stdout)


def running_paths(*, ignore_fds=(), ignore_self_arguments=False, roots=()):
    """Observe executable, cwd, open-file and absolute command argument paths.

    Failed process inspection refuses cleanup rather than treating unknown as idle.
    Only a caller that names its roots accepts a warning about an unrelated mount.
    No process is launched, stopped or signaled by cleanup.
    """
    # lsof repeats shared executables/libraries for many processes. Resolve each
    # distinct path once; duplicates carry no extra use/protection information.
    # Only descriptors held by this move are internal. Keep our cwd and
    # other open-file observations alongside all observations of other PIDs.
    own_pid, ignored = str(os.getpid()), set(map(str, ignore_fds))
    paths, identities, ambiguous = set(), set(), set()
    for pid, descriptor, device, inode, names in open_file_records(roots):
        if pid == own_pid and descriptor in ignored:
            continue
        paths.update(names)
        try:
            # D is hexadecimal on Darwin. i is the decimal inode number.
            device_number = int(device, 16 if device.startswith('0x') else 10)
            inode_number = int(inode, 10)
            if device_number < 0 or inode_number <= 0:
                raise ValueError('missing file identity')
        except (AttributeError, TypeError, ValueError):
            for name in names:
                if changed := _AMBIGUOUS_LSOF_NAME.search(name):
                    ambiguous.add(name[:changed.start()])
        else:
            identities.add((device_number, inode_number))
    command_fields = 'pid=,command=' if ignore_self_arguments else 'command='
    commands = os.fsdecode(subprocess.check_output(['/bin/ps', '-axo', command_fields])).splitlines()
    if ignore_self_arguments:
        # Rollback retirement takes the source pathname on its own command line.
        # Its cwd and unrelated open descriptors still count as actual use.
        pid_commands = (line.lstrip().partition(' ') for line in commands)
        commands = [command for pid, _, command in pid_commands if pid != own_pid]
    # Each distinct command line is parsed once (CL-376: many processes share one).
    for line in set(commands):
        for argument in command_arguments(line):
            value = argument.split('=', 1)[-1] if argument.startswith('-') else argument
            if value.startswith('/'):
                paths.add(value)
    prefixes = set()
    for hint in ambiguous:
        # Resolve only the known parent, leaving a possibly partial basename.
        parent, _, fragment = hint.rpartition('/')
        canonical = os.fspath(Path(parent or '/').resolve()).rstrip('/')
        prefixes.add((canonical + '/' + fragment).casefold())
    return ProcessSnapshot(resolved_process_paths(paths), identities, sorted(prefixes))


def resolved_process_paths(paths):
    """Reuse parent resolution within one observation, including aliased arguments."""
    parents = {}
    resolved = []
    for raw in sorted(paths):
        path = Path(raw)
        parent = path.parent
        if parent not in parents:
            parents[parent] = parent.resolve()
        canonical = parents[parent] / path.name
        if path.name == '..':
            canonical = canonical.parent.parent
        elif observed_link(canonical):
            canonical = canonical.resolve()
        resolved.append(canonical)
    return resolved


def observed_link(path):
    """Whether an observed name is a symlink; an unsearchable parent keeps the name.

    A system file in a directory this user cannot search (for example
    /private/var/db/analyticsd/events.allowlist) raised EACCES and stopped every
    retirement. The name stays in the snapshot as observed text, so a name below a
    bundle root still holds that bundle by prefix. Only a link inside a directory
    this user cannot search goes unfollowed. A process that opens bundle files
    through such a link still shows its open files by device and inode identity
    (lsof D/i, used_items entries); a link named only in process arguments, with
    no open file, cwd or executable in the bundle, no longer holds it. Other
    errors stop the scan as before.
    """
    try:
        return path.is_symlink()
    except PermissionError:
        return False


_SHELL_SYNTAX = re.compile(r'[\'"\\]')
_SHELL_SPACE = re.compile(r'[ \t\r\n]+')


def command_arguments(line):
    """The words of one ps command line, as shlex.split gives them.

    A line with no quote and no backslash splits at shlex's own whitespace set;
    the result is the same and needs no per-character parse (CL-376 speed).
    """
    if not _SHELL_SYNTAX.search(line):
        return [word for word in _SHELL_SPACE.split(line) if word]
    try:
        return shlex.split(line)
    except ValueError:
        # An unmatched quote is possible in a process title; lsof still
        # supplies cwd/executable/open files. Preserve absolute fragments.
        return line.split()


def used_items(processes, items, *, entries=None):
    """Match observed use of the candidate roots, including staged aliases.

    When supplied, entries is the inventory belonging to this one candidate.
    File identities are unchanged by a rename and independent of display text.

    One prefix test per observed path, in C (CL-376 speed): no pathlib parent
    objects for each of many thousand paths.
    """
    roots = {os.fspath(item): item for item in items}
    identities = getattr(processes, 'identities', ())
    if entries is not None and identities and any(stamp[:2] in identities for stamp in entries.values()):
        return set(roots.values())
    prefixes = {root: root.rstrip('/') + '/' for root in roots}
    below_any = tuple(prefixes.values())
    used = set()
    for path in processes:
        text = os.fspath(path)
        if text in roots:
            used.add(roots[text])
        if text.startswith(below_any):
            used.update(item for root, item in roots.items() if text.startswith(prefixes[root]))
    ambiguous = getattr(processes, 'ambiguous_prefixes', ())
    if ambiguous:
        for root, item in roots.items():
            folded = root.rstrip('/').casefold()
            if any(folded.startswith(hint) or hint.startswith(folded + '/') for hint in ambiguous):
                used.add(item)
    return used


class TrashGateError(ValueError):
    """The final observation did not authorize a move."""


class TrashHold(TrashGateError):
    """A fresh observation found an applicable protection."""


class TrashLedgerReplaced(ValueError):
    def __init__(self):
        super().__init__('ledger replaced during run')


class TrashReceiptWriteError(OSError):
    """A native move was confirmed but the receipt write failed."""


def final_trash_move(*, check_tickets=None, check_protections, check_entries, process_reader,
                     roots, move, current_stage=None, ledger_generation=None, deadline=None,
                     process_reason='running process began using item; stopped'):
    """Authorize and rename one prepared entry, without queuing its authorization."""
    started = time.monotonic_ns()
    try:
        if check_tickets is not None:
            check_tickets()
        protected_entries = check_protections()
        if current_stage is not None and protected_entries is None:
            raise TrashGateError('final Trash gate requires entries for recovery checks')
        if protected_entries is not None and (hold := recorded_stage_hold(
                protected_entries, current_stage, ledger_generation=ledger_generation)):
            raise TrashHold(hold)
        entries = check_entries()
        if deadline is not None and time.monotonic() >= deadline:
            raise TrashGateError('scratch apply reached its time limit; stopped')
        process_started = time.monotonic_ns()
        if used_items(process_reader(), roots, entries=entries):
            raise TrashHold(process_reason)
        if deadline is not None and time.monotonic() >= deadline:
            raise TrashGateError('scratch apply reached its time limit; stopped')
    except TrashGateError:
        raise
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as error:
        raise TrashGateError(str(error)) from error
    destination = move()
    finished = time.monotonic_ns()
    return destination, {'final_gate_ms': (finished - started) / 1_000_000,
                         'residual_window_ms': (finished - process_started) / 1_000_000}


def trash_identity(metadata):
    return stage_identity(metadata_stamp(metadata))


TRASH_MOVE_ROUTES = {'bundle', 'build', 'evidence', 'slot'}


def trash_move_ledger_path():
    trash = fixture_trash()
    if trash is not None:
        key = hashlib.sha256(os.fsencode(trash)).hexdigest()[:16]
        return trash.parent / ('.checklist-trash-moves-' + key + '.jsonl')
    return publication.publication_path().with_name('.checklist-trash-moves.jsonl')


def append_trash_move_ledger(rows):
    def stamp():
        recorded_at = datetime.now(timezone.utc).isoformat()
        for row in rows:
            yield dict(row, recorded_at=recorded_at) if row['state'] == 'intent' else row

    return append_move_records(trash_move_ledger_path(), stamp())


def move_ledger_generation(path):
    try:
        return trash_identity(path.lstat())
    except FileNotFoundError:
        return None


def append_move_records(path, rows, *, generation=None, intents=()):
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    if generation is not None and move_ledger_generation(path) != generation:
        raise TrashLedgerReplaced()
    flags = os.O_RDWR | os.O_APPEND | os.O_NOFOLLOW | os.O_NONBLOCK
    if generation is None:
        flags |= os.O_CREAT
    try:
        fd = os.open(path, flags, 0o600)
    except OSError as error:
        if generation is not None and move_ledger_generation(path) != generation:
            raise TrashLedgerReplaced() from error
        raise
    with os.fdopen(fd, 'r+b', buffering=0) as output:
        fd = output.fileno()
        fcntl.flock(fd, fcntl.LOCK_EX)
        metadata = os.fstat(fd)
        identity = trash_identity(metadata)
        if generation is not None and (identity != generation or move_ledger_generation(path) != generation):
            raise TrashLedgerReplaced()
        if (not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != os.getuid() or metadata.st_nlink != 1
                or move_ledger_generation(path) != identity):
            raise ValueError('Trash ledger must be a caller-owned regular file: ' + str(path))
        if intents:
            with os.fdopen(os.dup(fd), 'rb') as source:
                recorded, outcomes, _, _, _ = parse_trash_move_ledger(path, source, metadata_stamp(metadata))
            if any(intent['id'] in outcomes or not matching_move_intent(recorded, intent)
                   for intent in intents):
                raise TrashLedgerReplaced()
        # Preserve a partial prior write so the reader can report incomplete coverage.
        payload = ''.join(json.dumps(row) + '\n' for row in rows)
        if payload:
            data = ('\n' + payload).encode()
            if output.write(data) != len(data):
                raise OSError('incomplete write to Trash ledger: ' + str(path))
            os.fsync(fd)
        if generation is not None and move_ledger_generation(path) != generation:
            raise TrashLedgerReplaced()
    if not payload:
        return identity
    parent_fd = os.open(path.parent, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        os.fsync(parent_fd)
    finally:
        os.close(parent_fd)
    return identity


def matching_move_intent(recorded, intent):
    observed = recorded.get(intent['id'], {})
    return all(observed.get(key) == value for key, value in intent.items())


def trash_parent_identity(metadata):
    identity = trash_identity(metadata)
    if identity[2] != stat.S_IFDIR or identity[3] is None:
        raise ValueError('Trash move parent identity unavailable')
    return [*identity[:2], identity[3]]


class TrashReceiptBatch:
    """Keep an intent durable before a native move and record its returned destination."""

    def __init__(self, route, sources, *, destinations=None):
        if route not in TRASH_MOVE_ROUTES:
            raise ValueError('unknown Trash move route: ' + str(route))
        self.route = route
        self.sources = tuple(Path(source).absolute() for source in sources)
        self.destinations = {Path(source).absolute(): Path(destination)
                             for source, destination in (destinations or {}).items()}
        self.intents = {}
        self.outcomes = {}
        self.staged = {}
        self.rename = None

    def __enter__(self):
        self.rename = ctypes.CDLL(None, use_errno=True).renameatx_np
        self.rename.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_int, ctypes.c_char_p, ctypes.c_uint]
        self.rename.restype = ctypes.c_int
        for source in self.sources:
            identity = trash_identity(source.lstat())
            if identity[3] is None:
                raise ValueError('Trash move source identity unavailable: ' + str(source))
            nonce = uuid.uuid4().hex
            name = f'{source.stem}-.checklist-trash-{nonce}{source.suffix}'
            if not name.startswith('.'):
                name = '.' + name
            if len(os.fsencode(name)) > 255:
                name = f'.entry-.checklist-trash-{nonce}'
            staged = source.with_name(name)
            intent = {'version': 1, 'state': 'intent', 'id': nonce,
                      'route': self.route, 'source': str(source), 'identity': identity,
                      'staged': str(staged),
                      'source_parent': trash_parent_identity(source.parent.lstat())}
            if (destination := self.destinations.get(source)) is not None:
                if not destination.is_absolute() or destination in (source, staged):
                    raise ValueError('invalid prepared Trash destination: ' + str(destination))
                parent = trash_parent_identity(destination.parent.lstat())
                intent.update(destination=str(destination), destination_parent=parent)
            self.intents[source] = intent
        self.ledger_path = trash_move_ledger_path()
        self.generation = None
        if self.intents:
            self.generation = append_trash_move_ledger(self.intents.values())
            if self.generation is None:
                self.generation = move_ledger_generation(self.ledger_path)
        return self

    def _rename(self, source, old, new, identity):
        fd = os.open(source.parent, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
        try:
            intent = self.intents[source]
            if trash_parent_identity(os.fstat(fd)) != intent['source_parent']:
                raise ValueError('Trash move source parent changed: ' + str(source.parent))
            if trash_identity(os.stat(old.name, dir_fd=fd, follow_symlinks=False)) != identity:
                raise ValueError('Trash move source identity changed: ' + str(old))
            # RENAME_EXCL | RENAME_NOFOLLOW_ANY. Bind the parent and refuse
            # to replace another entry on either stage or recovery.
            if self.rename(fd, os.fsencode(old.name), fd, os.fsencode(new.name), 0x04 | 0x10):
                error = ctypes.get_errno()
                raise OSError(error, os.strerror(error), str(old), None, str(new))
        finally:
            os.close(fd)

    def stage(self, source):
        source = Path(source).absolute()
        intent = self.intents[source]
        staged = Path(intent['staged'])
        self._rename(source, source, staged, intent['identity'])
        self.staged[source] = staged
        observed = trash_identity(staged.lstat())
        if observed != intent['identity']:
            self._rename(source, staged, source, observed)
            self.staged.pop(source)
            raise ValueError('Trash move source was replaced while staging: ' + str(source))
        return staged

    def restore(self, source):
        source = Path(source).absolute()
        if source not in self.staged:
            return False
        staged = self.staged[source]
        try:
            self._rename(source, staged, source, self.intents[source]['identity'])
        except FileNotFoundError:
            if not os.path.lexists(staged):
                return False
            raise
        except (OSError, ValueError) as error:
            raise ValueError(f'Trash stage retained at {staged}: {error}') from error
        self.staged.pop(source)
        return True

    def retain(self, source):
        source = Path(source).absolute()
        if source not in self.staged and source not in self.outcomes:
            intent = self.intents[source]
            self.outcomes[source] = {'version': 1, 'state': 'retained', 'id': intent['id']}

    def record(self, source, destination, logical_bytes=None, *, final_gate_ms=None):
        source, destination = Path(source).absolute(), Path(destination)
        intent = self.intents[source]
        if source in self.outcomes or not destination.is_absolute() or source == destination:
            raise ValueError('invalid native Trash result for ' + str(source))
        timing = {} if final_gate_ms is None else {'final_gate_ms': final_gate_ms}
        parent = intent.get('destination_parent')
        try:
            if 'destination' in intent and str(destination) != intent['destination']:
                raise ValueError('native Trash result differs from the prepared destination')
            for location in (source, Path(intent['staged'])):
                try:
                    still_here = trash_identity(location.lstat()) == intent['identity']
                except FileNotFoundError:
                    continue
                if still_here:
                    raise ValueError('native Trash result left the original entry at ' + str(location))
            try:
                observed_parent = trash_parent_identity(destination.parent.lstat())
                if parent is not None and observed_parent != parent:
                    raise ValueError('Trash destination parent changed: ' + str(destination.parent))
                parent = observed_parent
                if trash_identity(destination.lstat()) != intent['identity']:
                    raise ValueError('Trash destination identity does not match ' + str(source))
            except (FileNotFoundError, PermissionError):
                # The native result names the destination. The reader checks identity before counting it.
                pass
        except (OSError, ValueError) as error:
            self.outcomes[source] = {'version': 1, 'state': 'unverified', 'id': intent['id'],
                                     'destination': str(destination), 'reason': str(error), **timing}
            raise ValueError(f'Unverified Trash result at {destination}: {error}') from error
        self.outcomes[source] = {'version': 1, 'state': 'moved', 'id': intent['id'],
                                 'destination': str(destination), 'destination_parent': parent,
                                 'logical_bytes': logical_bytes, **timing}

        try:
            self._persist((source,))
        except (OSError, ValueError) as error:
            raise TrashReceiptWriteError(
                f'Could not persist the confirmed Trash move to {destination}: {error}') from error

    def _persist(self, sources):
        outcomes = {source: self.outcomes[source] for source in sources if source in self.outcomes}
        witnesses = [{**self.intents[source], **row, 'generation': self.generation}
                     for source, row in outcomes.items() if row['state'] == 'moved']
        try:
            if self.generation is None:
                raise TrashLedgerReplaced()
            append_move_records(self.ledger_path, outcomes.values(), generation=self.generation,
                                intents=tuple(self.intents[source] for source in sources))
        except TrashLedgerReplaced:
            witnesses.append({'version': 1, 'state': 'replaced'})
        finally:
            # A later batch can lose the primary ledger too. Keep each
            # confirmed move independently of its primary generation.
            if witnesses:
                append_move_records(trash_move_witness_path(self.ledger_path), witnesses)

    def __exit__(self, *_):
        remaining = tuple(source for source in self.intents
                          if self.outcomes.get(source, {}).get('state') != 'moved')
        if remaining:
            self._persist(remaining)


def is_trash_stage(path):
    name = path.name
    return '-.checklist-trash-' in name and re.search(r'-\.checklist-trash-[0-9a-f]{32}(?:\.[^/]*)?\Z', name) is not None


SCRATCH_STAGE_NAME = re.compile(r'^\.(?:.*\.)?checklist-retiring-[0-9a-f]{32}$', re.DOTALL)


def stage_records_path():
    return publication.publication_path().with_name('.checklist-scratch-stages.jsonl')


def stage_identity(stamp):
    return [stamp[0], stamp[1], stat.S_IFMT(stamp[2]), stamp[6]]


def stage_parent_identity(stamp):
    if stamp and stat.S_ISDIR(stamp[2]) and stamp[6] is not None:
        return [stamp[0], stamp[1], stamp[6]]
    return None


def owned_regular(descriptor):
    metadata = os.fstat(descriptor)
    return stat.S_ISREG(metadata.st_mode) and metadata.st_uid == os.getuid()


class StageJournalUnavailable(ValueError):
    """Recovery provenance cannot be established for this cleanup pass."""


def journal_identity(value, integer_fields, *, allow_missing_birth=False):
    if not isinstance(value, list) or len(value) != integer_fields + 1:
        return False
    birth = value[-1]
    return (all(type(n) is int and n >= 0 for n in value[:-1])
            and ((allow_missing_birth and birth is None)
                 or (type(birth) in (float, int) and math.isfinite(birth) and birth > 0)))


def valid_stage_intent(record, nonce):
    name = record.get('name')
    source = record.get('source')
    if not (isinstance(name, str) and '/' not in name and SCRATCH_STAGE_NAME.fullmatch(name)
            and name.endswith('-' + nonce) and isinstance(source, str)
            and Path(source).is_absolute() and '\0' not in source
            and record.get('path') == str(Path(source).with_name(name))
            and journal_identity(record.get('identity'), 3, allow_missing_birth=True)):
        return False
    if 'source_parent' not in record or (record['source_parent'] is not None
                                         and not journal_identity(record['source_parent'], 2)):
        return False
    if 'destination' not in record:
        return 'destination_parent' not in record
    destination = record['destination']
    return (isinstance(destination, str) and Path(destination).is_absolute()
            and '\0' not in destination and 'destination_parent' in record
            and (record['destination_parent'] is None or journal_identity(record['destination_parent'], 2)))


def read_stage_records(*, include_finished=False):
    """Replay complete records; only an absent journal means no history."""
    path = stage_records_path()
    try:
        fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    except FileNotFoundError:
        return {}
    except OSError as error:
        raise StageJournalUnavailable(f'scratch stage journal unavailable at {path}: {error}') from error

    records = {}
    try:
        with os.fdopen(fd, 'rb') as source:
            if not owned_regular(source.fileno()) or os.fstat(source.fileno()).st_nlink != 1:
                raise ValueError('expected a caller-owned regular file with one link')
            written = set()
            for number, line in enumerate(source, 1):
                if not line.endswith(b'\n'):
                    raise ValueError(f'incomplete final append on line {number}')
                if not line.strip():
                    continue
                try:
                    record = json.loads(line)
                except (ValueError, RecursionError) as error:
                    raise ValueError(f'invalid record on line {number}') from error
                if not isinstance(record, dict) or record.get('version') != 2:
                    raise ValueError(f'unknown record format on line {number}')
                nonce = record.get('nonce')
                if not isinstance(nonce, str) or not re.fullmatch('[0-9a-f]{32}', nonce):
                    raise ValueError(f'invalid nonce on line {number}')
                state = record.get('state')
                if state in ('finished', 'restored', 'unused') and nonce not in written:
                    raise ValueError(f'terminal stage record without a written intent on line {number}')
                if state == 'finished' and include_finished and nonce in records:
                    records[nonce] = {**records[nonce], 'state': 'finished',
                                      'trash_confirmed': record.get('trash_confirmed') is True}
                elif state in ('finished', 'restored', 'unused'):
                    records.pop(nonce, None)
                elif state == 'written' and nonce not in written and valid_stage_intent(record, nonce):
                    written.add(nonce)
                    records[nonce] = record
                else:
                    raise ValueError(f'invalid stage intent on line {number}')
            if not written:
                raise ValueError('stage journal contains no complete intents')
    except (OSError, ValueError) as error:
        raise StageJournalUnavailable(f'scratch stage journal unavailable at {path}: {error}') from error
    return records


def metadata_stamp(metadata):
    birth = getattr(metadata, 'st_birthtime', None)
    # Use the Darwin stat value consistently across Python versions. A
    # filesystem without a positive birth time cannot establish provenance.
    birth = birth if birth is not None and math.isfinite(birth) and birth > 0 else None
    return (metadata.st_dev, metadata.st_ino, metadata.st_mode, metadata.st_size,
            metadata.st_mtime_ns, metadata.st_ctime_ns, birth, metadata.st_nlink)


def read_trash_move_ledger(path):
    """Return the readable subset of the standalone retirement ledger."""
    try:
        fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    except FileNotFoundError:
        return {}, {}, [], None, None
    with os.fdopen(fd, 'rb') as source:
        fcntl.flock(fd, fcntl.LOCK_SH)
        if not owned_regular(fd) or os.fstat(fd).st_nlink != 1:
            raise ValueError('Trash ledger must be a caller-owned regular file')
        stamp = metadata_stamp(os.fstat(fd))
        return parse_trash_move_ledger(path, source, stamp)


def parse_trash_move_ledger(path, source, stamp):
    intents, outcomes, issues = {}, {}, []
    ledger_started_at = None
    for line in source:
        if not line.strip():
            continue
        try:
            row = json.loads(line)
            record_id = row['id']
            if type(row['version']) is not int or row['version'] != 1 or not re.fullmatch('[0-9a-f]{32}', record_id):
                raise ValueError('invalid Trash ledger ID or version')
            if 'final_gate_ms' in row:
                elapsed = row['final_gate_ms']
                if (type(elapsed) not in (int, float) or elapsed < 0
                        or (isinstance(elapsed, float) and not math.isfinite(elapsed))):
                    raise ValueError('invalid final Trash gate timing')
            if row['state'] == 'intent':
                source_name = row['source']
                if (not Path(source_name).is_absolute() or '\0' in source_name
                        or row['route'] not in TRASH_MOVE_ROUTES
                        or not journal_identity(row['identity'], 3)
                        or not journal_identity(row['source_parent'], 2)
                        or record_id in intents):
                    raise ValueError('invalid Trash move intent')
                if 'staged' in row:
                    staged = row['staged']
                    stage_path = Path(staged)
                    if ('\0' in staged or not stage_path.is_absolute()
                            or stage_path.parent != Path(source_name).parent
                            or stage_path == Path(source_name) or not is_trash_stage(stage_path)):
                        raise ValueError('invalid Trash move stage')
                if 'destination' in row or 'destination_parent' in row:
                    destination = row['destination']
                    parent = row['destination_parent']
                    if (not Path(destination).is_absolute() or '\0' in destination
                            or Path(destination) in (Path(source_name), Path(row.get('staged', source_name)))
                            or parent is not None and not journal_identity(parent, 2)):
                        raise ValueError('invalid Trash move destination')
                if 'recorded_at' in row:
                    recorded_at = datetime.fromisoformat(row['recorded_at'])
                    if recorded_at.tzinfo != timezone.utc:
                        raise ValueError('Trash intent timestamp must be in UTC')
                    if ledger_started_at is None:
                        ledger_started_at = recorded_at.isoformat()
                elif ledger_started_at is not None:
                    issue = 'Trash move intent lacks a timestamp after ledger start'
                    if issue not in issues:
                        issues.append(issue)
                intents[record_id] = row
            elif row['state'] == 'moved':
                destination = row['destination']
                parent = row['destination_parent']
                logical = row['logical_bytes']
                if (not Path(destination).is_absolute() or '\0' in destination
                        or parent is not None and not journal_identity(parent, 2)
                        or logical is not None and (type(logical) is not int or logical < 0)
                        or record_id not in intents or record_id in outcomes):
                    raise ValueError('invalid Trash move receipt')
                intent = intents[record_id]
                if ('destination' in intent and destination != intent['destination']
                        or intent.get('destination_parent') is not None and parent != intent['destination_parent']):
                    raise ValueError('Trash move receipt differs from the prepared destination')
                outcomes[record_id] = row
            elif row['state'] == 'retained':
                if (record_id not in intents or record_id in outcomes
                        or 'reason' in row and not isinstance(row['reason'], str)):
                    raise ValueError('invalid retained Trash move receipt')
                outcomes[record_id] = row
            elif row['state'] == 'unverified':
                destination = row['destination']
                if (record_id not in intents or record_id in outcomes
                        or not Path(destination).is_absolute() or '\0' in destination
                        or not isinstance(row['reason'], str)):
                    raise ValueError('invalid unverified Trash move result')
                outcomes[record_id] = row
            else:
                raise ValueError('unknown Trash ledger state')
        except (KeyError, TypeError, ValueError):
            issue = 'Trash ledger contains an invalid or incomplete record: ' + str(path)
            if issue not in issues:
                issues.append(issue)
    return intents, outcomes, issues, stamp, ledger_started_at


def trash_move_witness_path(ledger_path):
    return ledger_path.with_name(ledger_path.stem + '-witness.jsonl')


def read_trash_move_witness(ledger_path):
    """Find confirmed moves whose standalone receipt is unavailable."""
    path = trash_move_witness_path(ledger_path)
    try:
        fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    except FileNotFoundError:
        return [], False, []
    witnesses, issues = {}, []
    replaced = False
    with os.fdopen(fd, 'rb') as source:
        fcntl.flock(fd, fcntl.LOCK_SH)
        if not owned_regular(fd) or os.fstat(fd).st_nlink != 1:
            raise ValueError('Trash confirmation journal must be a caller-owned regular file')
        for line in source:
            if not line.strip():
                continue
            try:
                row = json.loads(line)
                if type(row['version']) is not int or row['version'] != 1:
                    raise ValueError('invalid Trash confirmation version')
                if row['state'] == 'replaced':
                    replaced = True
                    continue
                if not (
                    row['state'] == 'moved' and re.fullmatch('[0-9a-f]{32}', row['id'])
                    and row['route'] in TRASH_MOVE_ROUTES
                    and all(Path(row[key]).is_absolute() and '\0' not in row[key]
                            for key in ('source', 'destination'))
                    and journal_identity(row['identity'], 3)
                    and journal_identity(row['source_parent'], 2)
                    and (row['generation'] is None or journal_identity(row['generation'], 3))
                    and (row['destination_parent'] is None or journal_identity(row['destination_parent'], 2))
                    and (row['logical_bytes'] is None
                         or (type(row['logical_bytes']) is int and row['logical_bytes'] >= 0))
                ):
                    raise ValueError('invalid Trash confirmation')
                witnesses[row['id']] = row
            except (KeyError, TypeError, ValueError):
                issue = 'Trash confirmation journal contains an invalid or incomplete record: ' + str(path)
                if issue not in issues:
                    issues.append(issue)
    if not witnesses:
        return [], replaced, issues
    try:
        intents, outcomes, _, stamp, _ = read_trash_move_ledger(ledger_path)
    except (OSError, ValueError) as error:
        issues.append('could not reconcile Trash confirmations: ' + str(error))
        intents, outcomes, stamp = {}, {}, None
    generation = stage_identity(stamp) if stamp is not None else None
    moves = []
    for nonce, witness in witnesses.items():
        intent, outcome = intents.get(nonce, {}), outcomes.get(nonce, {})
        replaced |= generation != witness['generation'] or nonce not in intents
        if (outcome.get('state') == 'moved'
                and all(intent.get(key) == witness[key] for key in ('source', 'identity', 'source_parent', 'route'))
                and all(outcome.get(key) == witness[key] for key in ('destination', 'destination_parent', 'logical_bytes'))):
            continue
        moves.append(witness)
    return moves, replaced, issues


def recorded_stage_hold(entries, current_stage=None, *, standalone_only=False, ledger_generation=None):
    """Match unresolved journal records by physical identity across path changes."""
    if not entries:
        return None
    try:
        intents, outcomes, issues, stamp, _ = read_trash_move_ledger(trash_move_ledger_path())
        if current_stage is not None and current_stage[0] == 'standalone':
            expected = current_stage[1]
            nonce = expected['id']
            current_stage = ('standalone', nonce)
            if (not matching_move_intent(intents, expected) or nonce in outcomes or stamp is None
                    or (ledger_generation is not None and stage_identity(stamp) != ledger_generation)):
                return 'ledger replaced during run'
        if malformed := next((issue for issue in issues if 'invalid or incomplete record' in issue), None):
            raise ValueError(malformed)
        scratch = {} if standalone_only else read_stage_records()
    except (OSError, ValueError) as error:
        return 'could not check interrupted Trash stages: ' + str(error)

    pending = {}
    own_intent = None
    settled = set()
    for kind, records in (('standalone', intents), ('scratch', scratch)):
        for nonce, record in reversed(records.items()):
            if (kind, nonce) == current_stage:
                own_intent = record
                continue
            if kind == 'standalone':
                key = record['source'], tuple(record['identity']), tuple(record['source_parent'])
                outcome = outcomes.get(nonce)
                if outcome is not None and outcome['state'] == 'moved':
                    settled.add(key)
                if (outcome and outcome['state'] != 'unverified') or (outcome is None and key in settled):
                    continue
            pending.setdefault(tuple(record['identity'][:3]), []).append((nonce, record))
    if not pending:
        return None

    # Routes can retire an output or a ticket hand-in inside a candidate
    # container. Protect that payload if the container itself is a stage.
    root = next(iter(entries))
    ancestors = ((path, metadata_stamp(path.lstat())) for path in root.parents if path not in entries)
    for path, stamp in chain(entries.items(), ancestors):
        identity = stage_identity(stamp)
        matches = pending.get(tuple(identity[:3]))
        if not matches:
            continue
        original = path
        if (own_intent is not None and identity == own_intent['identity']
                and path.name == recorded_stage_name(own_intent)):
            # A retry can stage a verified ordinary source before the final
            # gate. Test the earlier intent against that exact source name.
            original = path.with_name(Path(own_intent['source']).name)
        for nonce, record in matches:
            birth, recorded_birth = identity[3], record['identity'][3]
            if birth is not None and recorded_birth is not None and birth != recorded_birth:
                continue
            if birth is not None and birth == recorded_birth and ordinary_stage_source(original, stamp, entries, record):
                continue
            return f'interrupted Trash move retained for recovery: {path} (intent {nonce})'
    return None


def recorded_stage_name(record):
    if 'name' in record:
        return record['name']
    return Path(record['staged']).name if 'staged' in record else None


def ordinary_stage_source(path, stamp, entries, record):
    # An unresolved intent can precede any rename. The original basename and
    # physical parent, with no staged sibling, are evidence the source is back.
    if path.name != Path(record['source']).name:
        return False
    if not stat.S_ISDIR(stamp[2]) and stamp[7] != 1:
        return False
    parent = entries.get(path.parent)
    if parent is None:
        parent = metadata_stamp(path.parent.lstat())
    if stage_parent_identity(parent) != record['source_parent'] or record['source_parent'] is None:
        return False
    stage_name = recorded_stage_name(record)
    if stage_name is None:
        return True
    try:
        path.with_name(stage_name).lstat()
    except FileNotFoundError:
        return True
    return False


def bundle_move_receipt(source, destination, size, original, *, timings, verification_error=None):
    row = {'action': 'post_install_bundle_trashed', 'path': str(source), 'trash': str(destination),
           'bytes': size, 'trash_identity': None, 'trash_parent_identity': None, **timings}
    if verification_error is not None:
        row.update(bytes=None, reason=str(verification_error))
        return row
    try:
        try:
            source_identity = trash_identity(source.lstat())
        except FileNotFoundError:
            pass
        else:
            if source_identity == original:
                raise ValueError('retired bundle source still exists')
        if original[-1] is None:
            raise ValueError('retired bundle identity has no birth time')
        row['trash_identity'] = original
        try:
            row['trash_parent_identity'] = trash_parent_identity(destination.parent.lstat())
            if trash_identity(destination.lstat()) != original:
                raise ValueError('bundle Trash destination identity does not match the source')
        except PermissionError:
            # The native result names the move and the source is absent. A
            # reader must still match this identity before counting its bytes.
            return row
    except (OSError, ValueError) as error:
        row.update(bytes=None, trash_identity=None, reason=str(error))
    return row


def bundle_hold(bundle, keep, paths, *, staged=None):
    if bundle == keep:
        return 'immediate previous bundle'
    kept_timestamp = previous_timestamp(keep) if keep else None
    timestamp = previous_timestamp(bundle)
    if kept_timestamp and timestamp and timestamp > kept_timestamp:
        return 'previous bundle from a later concurrent install'
    roots = {bundle.resolve()}
    if staged is not None:
        roots.add(staged.resolve())
    if any(roots.intersection(path.parents) for path in paths):
        return 'running process uses this bundle'
    return None


def check_bundle_protections(bundle, keep, before, *, staged=None):
    reason = bundle_hold(bundle, keep, executable_paths(), staged=staged)
    if reason:
        raise TrashHold(reason)
    if staged is not None and os.path.lexists(bundle):
        raise TrashHold('original bundle name reappeared before Trash move')

    path = staged if staged is not None else bundle
    # Obsolete apps have no authority over workspace markers, Git metadata or
    # interrupted moves nested in their payload.
    marker = '.checklist-workspace.json'
    for relative in before:
        name = relative.name.casefold()
        if name == marker:
            reason = 'workspace marker protects this bundle'
        elif name == '.git':
            reason = 'Git metadata protects this bundle'
        elif is_trash_stage(relative) or SCRATCH_STAGE_NAME.fullmatch(relative.name):
            reason = 'interrupted Trash move retained for recovery'
        else:
            continue
        entry = path / relative
        if os.path.lexists(entry):
            raise TrashHold(f'{reason}: {entry}')
    for parent in path.parents:
        if os.path.lexists(parent / marker):
            raise TrashHold('workspace marker protects this bundle: ' + str(parent / marker))
    if staged is not None:
        return {staged / relative: stamp for relative, stamp in bundle_inventory(staged).items()}


def check_bundle_entries(bundle, before, *, staged=None):
    path = staged if staged is not None else bundle
    changed = 'bundle changed before Trash move'
    try:
        after = bundle_inventory(path)
    except (FileNotFoundError, ValueError) as error:
        raise TrashHold(changed) from error
    root = Path('.')
    stamp = after[root]
    if staged is not None:
        # The adjacent rename can change the staged root's ctime.
        after[root] = (*stamp[:5], before[root][5], *stamp[6:])
    if after != before:
        raise TrashHold(changed)
    try:
        metadata = path.lstat()
    except FileNotFoundError as error:
        raise TrashHold(changed) from error
    if bundle_stamp(metadata) != stamp:
        raise TrashHold(changed)
    return {path / relative: entry for relative, entry in after.items()}


def move_staged_bundle(bundle, keep, before, ledger, mover, target):
    try:
        check_bundle_protections(bundle, keep, before)
        check_bundle_entries(bundle, before)
        staged = ledger.stage(bundle)
    except (OSError, ValueError):
        ledger.retain(bundle)
        raise
    destination = None
    try:
        original = trash_identity(staged.lstat())
        destination, timings = final_trash_move(
            check_protections=lambda: check_bundle_protections(bundle, keep, before, staged=staged),
            check_entries=lambda: check_bundle_entries(bundle, before, staged=staged),
            process_reader=lambda: running_paths(ignore_self_arguments=True, roots=(bundle, staged, staged.resolve())),
            roots=(bundle, staged, staged.resolve()),
            current_stage=('standalone', ledger.intents[bundle]),
            ledger_generation=ledger.generation,
            move=lambda: mover.move(staged, target),
            process_reason='running process uses this bundle',
        )
        return destination, original, timings
    finally:
        if destination is None and ledger.restore(bundle):
            ledger.retain(bundle)


def retire(bundles, keep=None, *, receipt=None):
    # Resolve aliases for process matching, but move the applications entry itself.
    paths = tuple(executable_paths())
    mover = None
    moved = 0;failed = False
    for bundle in bundles:
        if bundle.name.startswith('.Checklist-incoming-'):
            print('skipped: ' + str(bundle) + ' (install can be in progress)')
            continue
        if is_trash_stage(bundle):
            print('kept: ' + str(bundle) + ' (interrupted Trash move; retained for recovery)')
            continue
        reason = bundle_hold(bundle, keep, paths)
        if reason:
            print('kept: ' + str(bundle) + ' (' + reason + ')')
            continue
        if not bundle.exists() and not bundle.is_symlink():
            print('skipped: ' + str(bundle) + ' (bundle is already absent)')
            continue
        try:
            before = bundle_inventory(bundle)
            size = sum(info[3] for info in before.values() if not stat.S_ISDIR(info[2]))
            if mover is None:
                mover = TrashMover()
            target = mover.prepare(bundle, before[Path('.')])
            with TrashReceiptBatch('bundle', [bundle], destinations={bundle: target}) as ledger:
                try:
                    destination, original, timings = move_staged_bundle(bundle, keep, before, ledger, mover, target)
                except TrashHold as hold:
                    print('kept: ' + str(bundle) + ' (' + str(hold) + ')')
                    continue
                verification_error = None
                try:
                    try:
                        ledger.record(bundle, destination, logical_bytes=size, final_gate_ms=timings['final_gate_ms'])
                    except TrashReceiptWriteError as error:
                        print(str(error), file=sys.stderr)
                        failed = True
                except (OSError, ValueError) as error:
                    verification_error = error
                    print(f'unverified Trash move: {bundle} -> {destination} (final_gate_ms={timings["final_gate_ms"]})')
                    ledger.restore(bundle)
                    raise
                else:
                    moved += size
                    print(f'moved: {bundle} -> {destination} (final_gate_ms={timings["final_gate_ms"]})')
                finally:
                    if receipt is not None:
                        row = bundle_move_receipt(bundle, destination, size, original, timings=timings,
                                                  verification_error=verification_error)
                        try:
                            receipt(row)
                        except OSError as error:
                            print(f'Could not record the Trash move for {bundle}: {error}', file=sys.stderr)
                            failed = True
                        if row['trash_identity'] is None:
                            print(f'Could not verify Trash receipt for {bundle}: {row["reason"]}', file=sys.stderr)
                            failed = True
        except (OSError, ValueError, subprocess.SubprocessError) as error:
            detail = error.stderr.strip() if isinstance(error, subprocess.CalledProcessError) and error.stderr else str(error)
            print('failed: ' + str(bundle) + ' (' + detail + ')', file=sys.stderr)
            failed = True
    print(f'Total size moved: {moved} bytes')
    return 1 if failed else 0


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_mutually_exclusive_group(required=True)
    modes.add_argument('--after-install', action='store_true', help='retire older unused copies after a successful install')
    modes.add_argument('--retire-previous', nargs='?', const='', metavar='PATH',
                       help='retire the previous bundle only after the installed checks pass; default: newest last-install.json under .local/build/')
    parser.add_argument('--keep', metavar='PATH', help='immediate previous bundle to retain; pass an empty string if none')
    parser.add_argument('--applications-root', type=Path, default=Path('/Applications'), help='applications folder (default: /Applications)')
    args = parser.parse_args()
    if args.after_install and args.keep is None: parser.error('--after-install requires --keep (or an empty string)')
    if not args.after_install and args.keep is not None: parser.error('--keep requires --after-install')
    applications = args.applications_root.expanduser().resolve()
    if not applications.is_dir(): raise ValueError('Applications folder does not exist: ' + str(applications))
    with publication_lock('rollback bundle retirement', inherited=inherited_fd()):
        log = os.environ.get('CHECKLIST_POST_INSTALL_CLEANUP_LOG')
        attempt = os.environ.get('CHECKLIST_POST_INSTALL_CLEANUP_ATTEMPT')
        if args.after_install and log and attempt:
            descriptor = os.open(log, os.O_WRONLY | os.O_APPEND | os.O_CREAT | os.O_NOFOLLOW | os.O_NONBLOCK, 0o600)
            with os.fdopen(descriptor, 'wb', buffering=0) as stream:
                metadata = os.fstat(stream.fileno())
                if not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != os.getuid():
                    raise ValueError('Bundle retirement receipt log is not a caller-owned regular file.')

                def receipt(row):
                    data = (json.dumps(dict(row, attempt=attempt)) + '\n').encode()
                    if stream.write(data) != len(data):
                        raise OSError('could not append the complete bundle retirement receipt')

                status = retire_selected(args, applications, receipt=receipt)
                receipt({'action': 'post_install_bundle_finished', 'status': status})
                return status
        return retire_selected(args, applications)


def retire_selected(args, applications, *, receipt=None):
    if args.after_install:
        keep = application_path(args.keep, applications) if args.keep else None
        if keep and not (keep.name.startswith('.Checklist-previous-') and keep.name.endswith('.app')):
            raise ValueError('--keep must name a .Checklist-previous-*.app bundle in the applications folder.')
        bundles = sorted(path for path in applications.iterdir() if path.name.startswith('.Checklist-') and path.name.endswith('.app'))
        return retire(bundles, keep, receipt=receipt)
    value = args.retire_previous
    if not value:
        value, record = latest_previous(REPO / '.local/build')
        if value is None:
            print('skipped: no previous bundle recorded in ' + str(record))
            print('Total size moved: 0 bytes')
            return 0
    bundle = application_path(value, applications)
    if not (bundle.name.startswith('.Checklist-previous-') and bundle.name.endswith('.app')):
        raise ValueError('--retire-previous requires a .Checklist-previous-*.app bundle in the applications folder.')
    return retire([bundle])


if __name__ == '__main__':
    try: sys.exit(main())
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        print('Bundle retirement failed: ' + str(error), file=sys.stderr)
        sys.exit(1)
