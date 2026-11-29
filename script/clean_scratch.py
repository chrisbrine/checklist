#!/usr/bin/env python3
"""Preview Checklist scratch cleanup; --apply moves eligible bytes to the Trash.

Logical byte counts are not a promise of recovered disk space (APFS/sparse files).
Session cleanup preserves unique evidence and Git metadata. Released fingerprinted
qualification runs retire whole after their evidence is preserved externally.
"""
import argparse
import ctypes
import errno
import fcntl
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing, nullcontext
from dataclasses import dataclass
from datetime import datetime
import hashlib
from itertools import chain
import json
import math
import os
from pathlib import Path
import plistlib
import re
import select
import shlex
import stat
import subprocess
import sys
import tempfile
import time
import uuid

import publication_lock as publication
from publication_lock import PublicationBusy, SCRATCH_WAIT_SECONDS, publication_lock
from retire_old_bundles import previous_timestamp

REPO = Path(__file__).resolve().parents[1]
BUILD_NAMES = {'.build', 'CompilationCache.noindex', 'CompilationCache', 'module-cache'}
QUIET_SECONDS = 45 * 60
UNMARKED_AGE_SECONDS = 7 * 24 * 60 * 60
WORKSPACE_MARKER = '.checklist-workspace.json'
BUILD_IDENTITY_NAMES = {'capture-manifest.json', 'build-info.json', 'source-manifest.json', WORKSPACE_MARKER}
RETIRING_NAME = re.compile(r'^\.(?:.*\.)?checklist-retiring-[0-9a-f]{32}$', re.DOTALL)
TICKET = re.compile(r'[A-Z][A-Z0-9]*-\d+')
# Status categories that end a ticket's work; its registered folders may retire (CL-359).
FINISHED = {'done', 'canceled', 'cancelled'}
DEFAULT_BUDGET_GB = 50.0
LARGE_FOLDER_BYTES = 10**9
APPLY_TIMED_OUT = 3
APPLY_RUN_ID = 'CHECKLIST_SCRATCH_APPLY_RUN_ID'
# Exact observations from this process's successful marker writes.
OWN_MARKER_WRITES = {}
# Bound planning and preparation independently of the per-path move checks.
ITEM_BATCH_SIZE = 32
MOVE_BATCH_SIZE = 256
MOVE_BATCH_BYTES = 64 * 1024
# Preview plans items in threads: lstat/scandir/hash release the GIL (CL-359 speed).
PREVIEW_WORKERS = 8


@dataclass(frozen=True)
class MarkerWrite:
    stamp: tuple
    root_stamp: "tuple | None"
    root_activity: int


def staging_name(path, token):
    suffix = '.checklist-retiring-' + token
    name = '.' + path.name + suffix
    return name if len(os.fsencode(name)) <= 255 else suffix


def recovery_siblings(source, staged=None):
    """Find interrupted staging names for this source in its rename parent."""
    parent = source.parent
    if parent.is_symlink():
        return []
    prefix = staging_name(source, '0' * 32)[:-32]
    staged_name = staged.name if staged is not None else None
    with os.scandir(parent) as entries:
        names = sorted(entry.name for entry in entries
                       if entry.name != staged_name and entry.name[:-32] == prefix
                       and RETIRING_NAME.fullmatch(entry.name))
    return [parent / name for name in names]


def recovery_reason(path):
    return 'interrupted retirement needs recovery; retained: ' + str(path)


def stage_records_path():
    return publication.publication_path().with_name('.checklist-scratch-stages.jsonl')


def stage_nonce(staged):
    return staged.name.rsplit('-', 1)[-1]


def stage_identity(stamp):
    return [stamp[0], stamp[1], stat.S_IFMT(stamp[2]), stamp[6]]


def stage_parent_identity(stamp):
    if stamp and stat.S_ISDIR(stamp[2]) and stamp[6] is not None:
        return [stamp[0], stamp[1], stamp[6]]
    return None


def owned_regular(descriptor):
    metadata = os.fstat(descriptor)
    return stat.S_ISREG(metadata.st_mode) and metadata.st_uid == os.getuid()


def sync_directory(path):
    descriptor = os.open(path, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        os.fsync(descriptor)
    finally:
        os.close(descriptor)


@dataclass(frozen=True)
class StageSettlement:
    intent: dict
    path: Path
    observed: str
    outcome: str
    enclosing: "StageSettlement | None" = None
    rename_confirmed: bool = False


def fresh_stage_settlement(proof):
    """Check the recorded locations immediately before emitting a terminal row."""
    enclosing = proof.enclosing
    if enclosing is not None and fresh_stage_settlement(enclosing) is None:
        return None

    intent = proof.intent
    source = Path(intent['source'])
    destination = Path(intent['destination']) if 'destination' in intent else None
    if enclosing is not None:
        enclosing_source = Path(enclosing.intent['source'])
        source = staged_path(source, enclosing_source, enclosing.path)
        if destination is not None:
            destination = staged_path(destination, enclosing_source, enclosing.path)
    if proof.observed == 'finished':
        if destination is None:
            return None
        destination = proof.path.parent / destination.name
        if intent.get('source_parent') == intent.get('destination_parent'):
            source = proof.path.parent / source.name
    else:
        source = proof.path.parent / source.name
        if destination is not None and intent.get('source_parent') == intent.get('destination_parent'):
            destination = proof.path.parent / destination.name
    stage = source.with_name(intent['name'])
    expected_path = {'restored': source, 'staged': stage, 'finished': destination}[proof.observed]
    if proof.path != expected_path or intent['identity'][3] is None:
        return None

    locations = ((source, intent.get('source_parent')), (stage, intent.get('source_parent')),
                 (destination, intent.get('destination_parent')))
    parents = {}
    other_paths = {}
    for path, recorded_parent in locations:
        if path is None:
            continue
        parent = path.parent
        if parent not in parents:
            parents[parent] = stage_parent_identity(path_stamp(parent))
        if parents[parent] != recorded_parent or recorded_parent is None:
            return None
        if path != expected_path:
            try:
                other_paths[path] = path_stamp(path)
            except PermissionError:
                return None

    # Read the matching entry last. Even a link outside this directory
    # changes its link count without changing the directory's metadata.
    try:
        observed = path_stamp(expected_path)
    except PermissionError as error:
        # A native exclusive rename returned success, but TCC can deny reads
        # below Trash. In that case require both source names to be absent.
        if (error.errno not in (errno.EPERM, errno.EACCES) or not proof.rename_confirmed
                or proof.observed != 'finished' or any(stamp is not None for stamp in other_paths.values())):
            return None
    else:
        if not matches_stage_identity(observed, intent) or not unique_stage_entry(observed):
            return None
    if any(matches_stage_identity(stamp, intent) for stamp in other_paths.values()):
        return None
    if proof.observed != 'staged' and (stage == expected_path or other_paths.get(stage) is not None):
        return None
    terminal = {'version': 2, 'nonce': intent['nonce'], 'state': proof.outcome}
    if proof.rename_confirmed and 'allocated_bytes' in intent:
        terminal['trash_confirmed'] = True
    return terminal


def append_stage_journal(records):
    path = stage_records_path()
    flags = os.O_WRONLY | os.O_APPEND | os.O_CREAT | os.O_NOFOLLOW | os.O_NONBLOCK
    fd = os.open(path, flags, 0o600)
    settled = set()
    with os.fdopen(fd, 'wb', buffering=0) as output:
        if not owned_regular(output.fileno()) or os.fstat(output.fileno()).st_nlink != 1:
            raise ValueError('scratch stage journal must be a caller-owned regular file: ' + str(path))
        wrote = False
        for record in records:
            if isinstance(record, StageSettlement):
                record = fresh_stage_settlement(record)
                if record is None:
                    continue
                settled.add(record['nonce'])
            elif record.get('state') != 'written':
                raise ValueError('scratch stage terminal records require fresh proof')
            line = json.dumps(record).encode() + b'\n'
            if not wrote:
                # An interrupted append can leave a partial trailing line.
                line = b'\n' + line
            if output.write(line) != len(line):
                raise OSError('incomplete write to scratch stage journal')
            wrote = True
        if not wrote:
            return settled
        os.fsync(output.fileno())
    sync_directory(path.parent)
    return settled


def write_stage_records(entries, allocated=None, *, run_id=None, logical=None):
    records = stage_index()
    settled = {}
    intents = []
    for source, staged, stamp, destination in entries:
        parent_stamp = path_stamp(source.parent)
        # A direct retry already has proof of the older outcome. Record it
        # before another rename can move the entry away from that proof.
        settled.update((record['nonce'], StageSettlement(record, source, state, state))
                       for record, state in matching_stage_intents(source, stamp, records, parent_stamp)
                       if state in ('restored', 'finished'))
        intent = {'version': 2, 'nonce': stage_nonce(staged), 'state': 'written', 'name': staged.name,
                  'source': str(source.absolute()), 'path': str(staged.absolute()),
                  'identity': stage_identity(stamp), 'source_parent': stage_parent_identity(parent_stamp)}
        if destination is not None:
            intent['destination'] = str(destination.absolute())
            intent['destination_parent'] = stage_parent_identity(path_stamp(destination.parent))
        if allocated is not None and source in allocated:
            intent['allocated_bytes'] = allocated[source]
        if run_id is not None and destination is not None:
            intent.update(run_id=run_id, logical_bytes=logical[source])
        intents.append(intent)
    append_stage_journal(chain((settled[nonce] for nonce in sorted(settled)), intents))
    return {intent['nonce']: intent for intent in intents}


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
    if not (isinstance(name, str) and '/' not in name and RETIRING_NAME.fullmatch(name)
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


def stage_index():
    by_inode = {}
    for record in read_stage_records().values():
        by_inode.setdefault(record['identity'][1], []).append(record)
    return by_inode


def matches_stage_identity(stamp, record):
    return stamp is not None and stage_identity(stamp) == record['identity']


def unique_stage_entry(stamp):
    # A directory's link count includes its structural links.
    return stat.S_ISDIR(stamp[2]) or stamp[7] == 1


def linked_stage_identities(entries, records):
    # Use the strongest evidence from the scan for each inode. A link
    # created during a scan can make two observations disagree.
    return {tuple(stage_identity(stamp)) for _, stamp in entries
            if stamp is not None and stamp[6] is not None and not unique_stage_entry(stamp)
            and any(record.get('source_parent') is not None and matches_stage_identity(stamp, record)
                    for record in records.get(stamp[1], ()))}


def matching_stage_intents(path, stamp, records, parent_stamp=None, *, linked=()):
    if not records or stamp is None or stamp[6] is None:
        return
    matching = [record for record in records.get(stamp[1], ()) if matches_stage_identity(stamp, record)]
    if not matching:
        return
    if not unique_stage_entry(stamp) or tuple(stage_identity(stamp)) in linked:
        # Hard links share the file identity. Names, including a source,
        # stage or destination name, cannot settle a linked intent.
        for record in matching:
            if record.get('source_parent') is not None:
                yield record, 'ambiguous'
        return
    parent = stage_parent_identity(parent_stamp if parent_stamp is not None else path_stamp(path.parent))
    if parent is None:
        return
    for record in matching:
        in_source_parent = parent == record.get('source_parent')
        if in_source_parent:
            if path.name == record['name']:
                yield record, 'staged'
                continue
            staged = path_stamp(path.parent / record['name'])
            if matches_stage_identity(staged, record):
                continue

            source_name = os.path.basename(record['source'])
            source = stamp if path.name == source_name else path_stamp(path.parent / source_name)
            if matches_stage_identity(source, record):
                if path.name == source_name and staged is None:
                    yield record, 'restored'
                continue

        destination = record.get('destination')
        if (isinstance(destination, str) and path.name == os.path.basename(destination)
                and parent == record.get('destination_parent')):
            yield record, 'finished'
        elif in_source_parent:
            yield record, 'staged'


def stage_provenance(path, stamp, records, linked=()):
    if stamp is None or stamp[1] not in records:
        return None
    identity = stage_identity(stamp)
    possible = {intent['nonce'] for intent in records[stamp[1]]
                if identity[:3] == intent['identity'][:3]
                and (identity[3] is None or intent['identity'][3] is None
                     or identity[3] == intent['identity'][3])}
    if not possible:
        return None
    for intent, state in matching_stage_intents(path, stamp, records, linked=linked):
        if state == 'staged':
            return 'recorded'
        if state in ('restored', 'finished'):
            possible.discard(intent['nonce'])
    # A known inode at a different parent or without birth evidence still
    # lacks an observed outcome. A rename must not erase its recovery hold.
    return 'unverified' if possible else None


def recovery_details(path, stamp, records, linked=()):
    provenance = stage_provenance(path, stamp, records, linked)
    if provenance is None:
        if not RETIRING_NAME.fullmatch(path.name):
            return {}
        provenance = 'unverified'
    return {'recovery_path': str(path), 'recovery_provenance': provenance}


def recovery_summary(entries, records, *, item=None):
    entries = ((path, stamp) for path, stamp in entries
               if RETIRING_NAME.fullmatch(path.name) or (stamp is not None and stamp[1] in records))
    linked = ()
    if records:
        entries = list(entries)
        linked = linked_stage_identities(entries, records)
    found = {}
    recorded_names = {record['name'] for intents in records.values() for record in intents}
    for path, stamp in entries:
        # Keep the fallback at a candidate or rename boundary and for known
        # journal names. Nested lookalikes alone are not evidence of a move.
        if (item is not None and path != item and within(path, item)
                and path.name not in recorded_names and not stage_provenance(path, stamp, records, linked)):
            continue
        if details := recovery_details(path, stamp, records, linked):
            found[details['recovery_path']] = details
    if not found:
        return {}
    ordered = sorted(found.values(), key=lambda details: details['recovery_provenance'] != 'recorded')
    return {**ordered[0], 'recovery_entries': ordered} if len(ordered) > 1 else ordered[0]


def recovery_entries(root, records):
    """Walk marker-held roots without hashing or building a full inventory."""
    stamp = path_stamp(root)
    yield root, stamp

    def descend(directory):
        with os.scandir(directory) as entries:
            children = sorted(entries, key=lambda entry: entry.name)
        for entry in children:
            if RETIRING_NAME.fullmatch(entry.name) or (records and entry.inode() in records):
                yield Path(entry.path), path_stamp(entry.path)
            if entry.is_dir(follow_symlinks=False):
                yield from descend(entry.path)

    if stamp and stat.S_ISDIR(stamp[2]):
        yield from descend(root)


def pending_recovery(item, entries, records):
    # An adjacent staged sibling can outlive an interrupted whole-root move.
    # Inspect it as well as the candidate's own inventory.
    siblings = ((path, path_stamp(path)) for path in recovery_siblings(item))
    return recovery_summary(chain(siblings, entries), records, item=item)


class ScratchTrash:
    """Prepare same-volume Trash paths before validation and rename in process."""

    def __init__(self):
        self.test_directory = os.environ.get('CHECKLIST_TRASH_DIR')
        if self.test_directory == '':
            raise ValueError('CHECKLIST_TRASH_DIR must name a temporary Trash folder.')
        self.directories = {}
        self.prepared_stages = {}
        self.rename = ctypes.CDLL(None, use_errno=True).renamex_np
        self.rename.argtypes = [ctypes.c_char_p, ctypes.c_char_p, ctypes.c_uint]
        self.rename.restype = ctypes.c_int

    def directory(self, path, directory, *, create=True):
        if self.test_directory is not None:
            result = Path(self.test_directory).expanduser().resolve()
            result.mkdir(parents=True, exist_ok=True)
            return result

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

    def prepare(self, path, entry):
        device, _, mode = entry[:3]
        if device not in self.directories:
            directory = self.directory(path, stat.S_ISDIR(mode))
            if directory.stat().st_dev != device:
                raise ValueError('Trash is on a different volume; retained: ' + str(path))
            self.directories[device] = directory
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

    def prepare_stages(self, entries, destinations=None, allocated=None, *, run_id=None, logical=None):
        stages = {path: (path.with_name(staging_name(path, uuid.uuid4().hex)), stamp)
                  for path, stamp in entries if path not in self.prepared_stages}
        if stages:
            destinations = destinations or {}
            records = write_stage_records(((path, staged, stamp, destinations.get(path))
                                           for path, (staged, stamp) in stages.items()), allocated,
                                          run_id=run_id, logical=logical)
            self.prepared_stages.update((path, staged) for path, (staged, _) in stages.items())
            return records
        return {}

    def stage(self, path):
        if path not in self.prepared_stages:
            self.prepare_stages([(path, metadata_stamp(path.lstat()))])
        staged = self.prepared_stages.pop(path)
        self.rename_exclusive(path, staged)
        return staged


def move_batches(entries):
    batch, size = [], 0
    for entry in entries:
        length = len(os.fsencode(entry[1])) + 1
        if batch and (len(batch) >= MOVE_BATCH_SIZE or size + length > MOVE_BATCH_BYTES):
            yield batch
            batch, size = [], 0
        batch.append(entry)
        size += length
    if batch:
        yield batch


def within(path, parent):
    return path == parent or parent in path.parents


def overlap(left, right):
    return within(left, right) or within(right, left)


def git_objects(repo):
    # Only objects reachable in the retained repository count, never the private
    # copy's index, unpushed commits or a file name that merely looks tracked.
    output = subprocess.check_output(['git', '-C', str(repo), 'rev-list', '--objects', '--all'])
    return {line.split(b' ', 1)[0].decode('ascii') for line in output.splitlines()}


def blob_id(path):
    digest = hashlib.sha1()
    with path.open('rb') as source:
        digest.update(f'blob {os.fstat(source.fileno()).st_size}\0'.encode())
        for block in iter(lambda: source.read(1024 * 1024), b''):
            digest.update(block)
    return digest.hexdigest()


def metadata_stamp(metadata):
    birth = getattr(metadata, 'st_birthtime', None)
    # Use the Darwin stat value consistently across Python versions. A
    # filesystem without a positive birth time cannot establish provenance.
    birth = birth if birth is not None and math.isfinite(birth) and birth > 0 else None
    return (metadata.st_dev, metadata.st_ino, metadata.st_mode, metadata.st_size,
            metadata.st_mtime_ns, metadata.st_ctime_ns, birth, metadata.st_nlink)


def path_stamp(path, *, follow_symlinks=False):
    try:
        return metadata_stamp(os.stat(path, follow_symlinks=follow_symlinks))
    except FileNotFoundError:
        return None


def stamps_match(expected):
    return all(path_stamp(path) == value for path, value in expected.items())


def inventory(root, *, allocated=None, require_stable_directories=False):
    """lstat every entry, including directories; never walk through links.

    Pre-order with each directory's children sorted by name: the same keys,
    values and order as sorted(Path.iterdir()) recursion, but with os.scandir
    names and string paths (no pathlib sorting or per-call parsing; CL-359 speed).
    """
    result = {}
    linked = set()
    lstat, scandir, is_dir = os.lstat, os.scandir, stat.S_ISDIR
    def visit(path, text):
        metadata = lstat(text)
        result[path] = metadata_stamp(metadata)
        if allocated is not None:
            identity = (metadata.st_dev, metadata.st_ino)
            allocated[path] = 0 if identity in linked else metadata.st_blocks * 512
            if not is_dir(metadata.st_mode) and metadata.st_nlink > 1:
                linked.add(identity)
        if is_dir(metadata.st_mode):
            with scandir(text) as entries:
                names = sorted(entry.name for entry in entries)
            prefix = text if text.endswith('/') else text + '/'
            for name in names:
                visit(path / name, prefix + name)
            if require_stable_directories and metadata_stamp(lstat(text)) != result[path]:
                raise ValueError('item changed during inspection/Trash moves; stopped')
    root = Path(root)
    visit(root, os.fspath(root))
    return result


def tree_summary(root):
    """(newest mtime/ctime in ns, logical bytes of non-directories) of a whole tree.

    The same values as from inventory(), without one path object and one dictionary
    row per entry (CL-376 speed). Links are never followed.
    """
    metadata = os.lstat(root)
    newest = max(metadata.st_mtime_ns, metadata.st_ctime_ns)
    if not stat.S_ISDIR(metadata.st_mode):
        return newest, metadata.st_size
    size, pending = 0, [os.fspath(root)]
    while pending:
        with os.scandir(pending.pop()) as entries:
            for entry in entries:
                metadata = entry.stat(follow_symlinks=False)
                newest = max(newest, metadata.st_mtime_ns, metadata.st_ctime_ns)
                if stat.S_ISDIR(metadata.st_mode):
                    pending.append(entry.path)
                else:
                    size += metadata.st_size
    return newest, size


def running_paths(*, ignore_fds=()):
    """Observe executable, cwd, open-file and absolute command argument paths.

    Failed process inspection refuses cleanup rather than treating unknown as idle.
    No process is launched, stopped or signaled by cleanup.
    """
    fields = '-Fpfn' if ignore_fds else '-Fpn'
    result = subprocess.run(['/usr/sbin/lsof', '-nP', '-a', '-u', str(os.getuid()), fields],
                            capture_output=True, text=True)
    if result.returncode != 0 or result.stderr.strip():
        raise ValueError('process inspection incomplete: ' + result.stderr.strip())
    # lsof repeats shared executables/libraries for many processes. Resolve each
    # distinct path once; duplicates carry no extra use/protection information.
    if ignore_fds:
        # Only the descriptors held by this move are internal. Keep our cwd
        # and other open-file observations, plus all observations of other PIDs.
        own_pid, own_process, internal = 'p' + str(os.getpid()), False, False
        ignored = {'f' + str(fd) for fd in ignore_fds}
        paths = set()
        for line in result.stdout.splitlines():
            if line.startswith('p'):
                own_process, internal = line == own_pid, False
            elif line.startswith('f'):
                internal = own_process and line in ignored
            elif line.startswith('n/') and not internal:
                paths.add(line[1:])
    else:
        paths = {line[1:] for line in result.stdout.splitlines() if line.startswith('n/')}
    commands = subprocess.check_output(['/bin/ps', '-axo', 'command='], text=True)
    # Each distinct command line is parsed once (CL-376: many processes share one).
    for line in set(commands.splitlines()):
        for argument in command_arguments(line):
            value = argument.split('=', 1)[-1] if argument.startswith('-') else argument
            if value.startswith('/'):
                paths.add(value)
    return resolved_process_paths(paths)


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
        elif canonical.is_symlink():
            canonical = canonical.resolve()
        resolved.append(canonical)
    return resolved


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


def used_items(processes, items):
    """The candidate roots that hold an observed path (the root itself or a path below it).

    One prefix test per observed path, in C (CL-376 speed): no pathlib parent
    objects for each of many thousand paths.
    """
    roots = {os.fspath(item): item for item in items}
    prefixes = {root: root.rstrip('/') + '/' for root in roots}
    below_any = tuple(prefixes.values())
    used = set()
    for path in processes:
        text = os.fspath(path)
        if text in roots:
            used.add(roots[text])
        if text.startswith(below_any):
            used.update(item for root, item in roots.items() if text.startswith(prefixes[root]))
    return used


def children(path):
    return sorted(path.iterdir()) if path.is_dir() and not path.is_symlink() else []


def matching_names(directory, name):
    folded = name.casefold()
    try:
        with os.scandir(directory) as entries:
            return [entry.name for entry in entries if entry.name.casefold() == folded]
    except FileNotFoundError:
        return []


def actual_name(directory, name):
    names = matching_names(directory, name)
    if len(names) > 1:
        raise ValueError('ambiguous case variants for ' + name)
    return names[0] if names else name


def actual_named_path(directory, name):
    return directory / actual_name(directory, name)


def pending_marker_release(root, stamp):
    # A failed exchange can outlive its process. Bind the recovery path to
    # the directory identity so a same-parent rename cannot hide it.
    return root.parent / f'.checklist-marker-release-{stamp[0]}-{stamp[1]}.displaced'


def workspace_marker_path(root):
    stamp = path_stamp(root)
    if stamp and stat.S_ISDIR(stamp[2]):
        pending = pending_marker_release(root, stamp)
        if path_stamp(pending) is not None:
            raise ValueError('workspace marker release needs inspection; preserved at ' + str(pending))
    return actual_named_path(root, WORKSPACE_MARKER)


def read_marker(root):
    """None means absent; malformed/linked markers refuse cleanup, never release it."""
    path = workspace_marker_path(root)
    try:
        metadata = path.lstat()
    except FileNotFoundError:
        return None
    if not stat.S_ISREG(metadata.st_mode) or metadata.st_size > 16384:
        raise ValueError('invalid workspace marker: ' + str(path))
    # Do not follow a marker swapped to a link after lstat.
    descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(descriptor, 'r', encoding='utf-8') as source:
        fcntl.flock(descriptor, fcntl.LOCK_SH | fcntl.LOCK_NB)
        return read_marker_data(source, path)


def read_marker_data(source, path):
    descriptor = source.fileno()
    before = metadata_stamp(os.fstat(descriptor))
    if not stat.S_ISREG(before[2]) or before[3] > 16384:
        raise ValueError('invalid workspace marker: ' + str(path))
    value = json.loads(source.read(16385))
    if before != path_stamp(path) or before != metadata_stamp(os.fstat(descriptor)):
        raise ValueError('workspace marker changed while reading: ' + str(path))
    if (not isinstance(value, dict) or type(value.get('version')) is not int or value['version'] != 1
            or not isinstance(value.get('session_id'), str) or not value['session_id'].strip()
            or not isinstance(value.get('purpose'), str) or not value['purpose'].strip()
            or type(value.get('released')) is not bool):
        raise ValueError('invalid workspace marker: ' + str(path))
    if 'source_fingerprint' in value:
        validate_fingerprint(value['source_fingerprint'])
    if 'workspace_identity' in value:
        identity = value['workspace_identity']
        if (not isinstance(identity, list) or len(identity) != 3
                or any(type(part) is not int or part < 0 for part in identity[:2])
                or type(identity[2]) not in (int, float)
                or not math.isfinite(identity[2]) or identity[2] <= 0):
            raise ValueError('invalid workspace directory identity: ' + str(path))
    if 'stage' in value and type(value['stage']) is not bool:
        raise ValueError('invalid workspace stage flag: ' + str(path))
    if 'quiet_root_ns' in value and (type(value['quiet_root_ns']) is not int or value['quiet_root_ns'] < 0):
        raise ValueError('invalid workspace quiet observation: ' + str(path))
    if ('pre_release_marker_ns' in value and
            (type(value['pre_release_marker_ns']) is not int or value['pre_release_marker_ns'] < 0)):
        raise ValueError('invalid pre-release marker observation: ' + str(path))
    if 'release_origin' in value and (not value['released'] or value['release_origin'] not in ('owner', 'ticket')):
        raise ValueError('invalid workspace release origin: ' + str(path))
    for field in ('tickets', 'released_for_tickets'):
        if field in value:
            validate_tickets(value[field])
    if 'ticket_binding' in value:
        validate_ticket_binding(value['ticket_binding'], value.get('tickets', []))
    return value


def validate_tickets(values):
    if (not isinstance(values, list) or not values
            or any(not isinstance(v, str) or not TICKET.fullmatch(v) for v in values)):
        raise ValueError('ticket keys must be a nonempty list of keys such as CL-10')
    return sorted(set(values))


def release_uuid(value):
    if not isinstance(value, str):
        raise ValueError('project and ticket identities must be UUIDs')
    return str(uuid.UUID(value))


def validate_ticket_binding(binding, tickets):
    if (not isinstance(binding, dict) or set(binding) != {'project_id', 'tickets'}
            or not isinstance(binding['tickets'], dict)
            or set(binding['tickets']) != set(validate_tickets(tickets))):
        raise ValueError('bind every registered ticket key to its immutable ticket ID in one project')
    ids = {key: release_uuid(value) for key, value in binding['tickets'].items()}
    if len(set(ids.values())) != len(ids):
        raise ValueError('ticket IDs must be distinct')
    return {'project_id': release_uuid(binding['project_id']), 'tickets': ids}


OWNER_RECORD = 'owner.json'
TICKETS_ENVIRONMENT = 'CHECKLIST_TICKETS'
OWNER_KINDS = {'evidence', 'build', 'slot', 'qualification', 'work'}


def requested_tickets(values=None, environ=None):
    """Ticket keys for a new folder (CL-359 item 0): --ticket values, else the
    CHECKLIST_TICKETS comma list. A creating tool refuses a folder without keys."""
    environ = os.environ if environ is None else environ
    keys = [key for key in (values or []) if key]
    if not keys:
        keys = [key.strip() for key in environ.get(TICKETS_ENVIRONMENT, '').split(',') if key.strip()]
    if not keys:
        raise ValueError('register the new folder with its tickets: pass --ticket KEY (repeatable) '
                         'or set CHECKLIST_TICKETS=CL-1,CL-2')
    return validate_tickets(keys)


def read_owner_record(folder):
    """The owner.json registration of a folder: None when absent. A linked,
    oversized or malformed record raises; cleanup then retains the folder."""
    path = Path(folder) / OWNER_RECORD
    try:
        metadata = path.lstat()
    except FileNotFoundError:
        return None
    if not stat.S_ISREG(metadata.st_mode) or metadata.st_size > 65536:
        raise ValueError('invalid owner record: ' + str(path))
    descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(descriptor, 'r') as source:
        value = json.loads(source.read(65537))
    if (not isinstance(value, dict) or type(value.get('version')) is not int or value['version'] != 1
            or value.get('kind') not in OWNER_KINDS):
        raise ValueError('invalid owner record: ' + str(path))
    value['tickets'] = validate_tickets(value.get('tickets'))
    return value


def write_owner_record(folder, tickets, kind, purpose=None, session_id=None):
    """Register an existing folder with its tickets in owner.json. A later
    registration of the same kind adds keys (a shared build capture); another
    kind is refused. The write is atomic."""
    folder = Path(folder)
    if folder.is_symlink() or not folder.is_dir():
        raise ValueError('owner record needs an existing directory, not a link: ' + str(folder))
    if kind not in OWNER_KINDS:
        raise ValueError('owner kind must be one of ' + ', '.join(sorted(OWNER_KINDS)))
    tickets = validate_tickets(list(tickets or []))
    previous = read_owner_record(folder)
    if previous and previous['kind'] != kind:
        raise ValueError(f'{folder} is registered as {previous["kind"]}, not {kind}')
    stamp = time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime())
    value = dict(previous or {'version': 1, 'kind': kind, 'created_at': stamp})
    value['tickets'] = validate_tickets(sorted(set(tickets) | set((previous or {}).get('tickets', []))))
    value['updated_at'] = stamp
    if purpose:
        value['purpose'] = purpose
    if session_id:
        value['session_id'] = session_id
    with tempfile.NamedTemporaryFile(mode='w', dir=folder, prefix=OWNER_RECORD + '.', delete=False) as output:
        json.dump(value, output, indent=2, sort_keys=True)
        output.write('\n')
        output.flush()
        os.fsync(output.fileno())
        temporary = Path(output.name)
    os.replace(temporary, folder / OWNER_RECORD)
    return value


def validate_fingerprint(value):
    if not isinstance(value, str) or not re.fullmatch('[0-9a-f]{64}', value):
        raise ValueError('qualification source fingerprint must be 64 lowercase hexadecimal characters')
    return value


# The caller's own native session, in host order. Claude Code exports
# CLAUDE_CODE_SESSION_ID (CL-359 review 40f793e6); CLAUDE_SESSION_ID is kept for older hosts.
SESSION_VARIABLES = ('CODEX_THREAD_ID', 'CLAUDE_CODE_SESSION_ID', 'CLAUDE_SESSION_ID', 'CHECKLIST_SESSION_ID')


def native_session(environ=None):
    environ = os.environ if environ is None else environ
    return next((environ[name] for name in SESSION_VARIABLES if environ.get(name)), None)


def caller_session(session_id=None):
    native = native_session()
    if native and session_id and native != session_id:
        raise ValueError('--session-id cannot override the host caller')
    value = native or session_id
    if not value or value in {'.', '..'} or '/' in value or not value.strip():
        raise ValueError('caller session unknown/invalid; supply your actual --session-id')
    return value


def mark_qualification(root, fingerprint, purpose, session_id=None, tickets=None):
    owner = caller_session(session_id)
    fingerprint = validate_fingerprint(fingerprint)
    with publication_lock('qualification marker'):
        return write_marker(root, owner, purpose, source_fingerprint=fingerprint, tickets=tickets)


def write_marker(root, session_id, purpose=None, release=False, source_fingerprint=None,
                 tickets=None, released_for_tickets=None, stage=None, over_budget_reason=None,
                 ticket_binding=None, expected_authority=None):
    """Only the recorded owner marks/releases a workspace; interrupted writes keep safe."""
    if root.is_symlink() or not root.is_dir():
        raise ValueError('workspace must be an existing directory, not a link')
    root = root.resolve()
    # A filesystem session binding takes precedence over a supplied marker owner.
    path_session = scratch_workspace_session(root)
    if path_session and path_session != session_id:
        raise ValueError('workspace belongs to another scratch session')
    previous = read_marker(root)
    if previous and previous['session_id'] != session_id:
        raise ValueError('only the owning session can change this workspace marker')
    if release and previous is None:
        raise ValueError('mark the workspace before releasing it')
    if not release and (not purpose or not purpose.strip()):
        raise ValueError('--mark requires a nonblank --purpose')
    value = dict(previous or {})
    value.update(version=1, session_id=session_id, purpose=previous['purpose'] if release else purpose)
    if stage:
        value['stage'] = True
    elif stage is False:
        value.pop('stage', None)
    if over_budget_reason is not None:
        value['over_budget_reason'] = over_budget_reason
    if source_fingerprint is not None:
        value['source_fingerprint'] = validate_fingerprint(source_fingerprint)
    if tickets is not None:
        value['tickets'] = validate_tickets(tickets)
    if ticket_binding is not None:
        value['ticket_binding'] = validate_ticket_binding(ticket_binding, value.get('tickets', []))
    elif tickets is not None and value.get('tickets') != (previous or {}).get('tickets'):
        value.pop('ticket_binding', None)
    if release and released_for_tickets is not None:
        value['released_for_tickets'] = validate_tickets(released_for_tickets)
        value['release_origin'] = 'ticket'
    else:
        value.pop('released_for_tickets', None)
        if release:
            value['release_origin'] = 'owner'
        else:
            value.pop('release_origin', None)
    value['released'] = release
    value.pop('quiet_root_ns', None)
    value.pop('pre_release_marker_ns', None)
    marker_path = workspace_marker_path(root)
    if release:
        if released_for_tickets is None and 'workspace_identity' not in value:
            if (identity := workspace_identity(root)) is not None:
                value['workspace_identity'] = identity
        publish_marker_release(marker_path, previous, value, expected_authority)
    else:
        if (identity := workspace_identity(root)) is not None:
            value['workspace_identity'] = identity
        else:
            value.pop('workspace_identity', None)
        with tempfile.NamedTemporaryFile(mode='w', dir=root, prefix=WORKSPACE_MARKER + '.',
                                         delete=False) as output:
            json.dump(value, output, sort_keys=True)
            output.write('\n')
            output.flush()
            os.fsync(output.fileno())
            os.replace(output.name, marker_path)
    return value


def marker_activity_ns(stamp, marker, observed_write=None):
    if (stamp == observed_write and marker and marker['released']
            and marker.get('pre_release_marker_ns') == stamp[4]):
        return stamp[4]
    return max(stamp[4:6])


def rename_release_marker(first, second, flags):
    rename = ctypes.CDLL(None, use_errno=True).renamex_np
    rename.argtypes = [ctypes.c_char_p, ctypes.c_char_p, ctypes.c_uint]
    rename.restype = ctypes.c_int
    if rename(os.fsencode(first), os.fsencode(second), flags | 0x10):  # RENAME_NOFOLLOW_ANY
        error = ctypes.get_errno()
        raise OSError(error, os.strerror(error), str(first), None, str(second))


def swap_release_marker(first, second):
    # RENAME_SWAP keeps the displaced inode available until verification.
    rename_release_marker(first, second, 0x02)


def watch_marker_writes(events, fd, *, directory=False):
    changes = (select.KQ_NOTE_WRITE | select.KQ_NOTE_EXTEND | select.KQ_NOTE_ATTRIB
               | select.KQ_NOTE_LINK | select.KQ_NOTE_DELETE | select.KQ_NOTE_REVOKE)
    if directory:
        changes |= select.KQ_NOTE_RENAME
    events.control([select.kevent(fd, filter=select.KQ_FILTER_VNODE,
                                  flags=select.KQ_EV_ADD | select.KQ_EV_CLEAR,
                                  fflags=changes)], 0, 0)


def release_root_entries(fd, marker_name):
    try:
        with os.scandir(fd) as entries:
            return {entry.name: metadata_stamp(entry.stat(follow_symlinks=False))[:4]
                    for entry in entries if entry.name != marker_name}
    except OSError:
        return None  # Incomplete observation cannot exempt directory activity.


def same_marker_after_swap(observed, prepared):
    # APFS updates the renamed inode's ctime. Its vnode watch independently
    # detects foreign writes and attribute changes, even with restored mtime.
    return observed is not None and observed[:5] == prepared[:5] and observed[6:] == prepared[6:]


def publish_marker_release(path, previous, value, expected_authority):
    root = path.parent
    flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK
    own = OWN_MARKER_WRITES.pop(path, None)
    fd = os.open(path, flags)
    with os.fdopen(fd, 'r', encoding='utf-8') as marker, closing(select.kqueue()) as changes, ExitStack() as fds:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        watch_marker_writes(changes, fd)
        root_fd = os.open(root, flags | os.O_DIRECTORY)
        fds.callback(os.close, root_fd)
        watch_marker_writes(changes, root_fd, directory=True)
        before = metadata_stamp(os.fstat(fd))
        if (not owned_regular(fd) or before[7] != 1 or read_marker_data(marker, path) != previous
                or (expected_authority is not None and install_release_stamp(root) != expected_authority)):
            raise ValueError('workspace marker changed or is not exclusively owned: ' + str(path))
        activity = marker_activity_ns(before, previous, own.stamp if own else None)
        value['pre_release_marker_ns'] = activity
        encoded = json.dumps(value, sort_keys=True) + '\n'
        if len(encoded.encode()) > 16384:
            raise ValueError('workspace marker is too large: ' + str(path))
        # Prepare outside the worker so the root clock only moves for the swap.
        with tempfile.TemporaryDirectory(dir=root.parent, prefix='.checklist-marker-release-') as staging:
            with tempfile.NamedTemporaryFile(mode='w', encoding='utf-8', dir=staging, delete=False) as output:
                temporary = Path(output.name)
                output.write(encoded)
                output.flush()
                os.utime(output.fileno(), ns=(activity, activity))
                os.fsync(output.fileno())
                prepared = metadata_stamp(os.fstat(output.fileno()))
                watch_marker_writes(changes, output.fileno())
                root_entries = release_root_entries(root_fd, path.name)
                root_before = metadata_stamp(os.fstat(root_fd))
                prior_events = changes.control(None, 3, 0)
                if (root_before != path_stamp(root) or before != path_stamp(path)
                        or before != metadata_stamp(os.fstat(fd))
                        or any(event.ident != root_fd for event in prior_events)):
                    raise ValueError('workspace marker changed during release: ' + str(path))
                # The displaced inode stays outside automatic temporary-file
                # cleanup unless it is proven safe to discard or restored.
                pending = pending_marker_release(root, root_before)
                rename_release_marker(temporary, pending, 0x04)  # RENAME_EXCL
                try:
                    swap_release_marker(pending, path)
                except OSError:
                    os.rename(pending, temporary)
                    raise
                root_written = path_stamp(root)
                written = path_stamp(path)
                displaced = path_stamp(pending)
                # APFS reports NOTE_DELETE for the displaced directory entry
                # even though the exchange keeps its inode linked at pending.
                observed_events = {event.ident: event for event in changes.control(None, 3, 0)}
                edits = {owner for owner, event in observed_events.items()
                         if owner != fd or event.fflags != select.KQ_NOTE_DELETE or event.flags & select.KQ_EV_ERROR}
                if output.fileno() in edits or not same_marker_after_swap(written, prepared):
                    raise ValueError('workspace marker changed during release; preserved at ' + str(pending))
                if fd in edits or not same_marker_after_swap(displaced, before):
                    try:
                        swap_release_marker(pending, path)
                    except OSError as error:
                        raise ValueError('workspace marker changed during release; preserved at ' + str(pending)) from error
                    if not same_marker_after_swap(path_stamp(pending), prepared):
                        raise ValueError('workspace marker changed during release; preserved at ' + str(pending))
                    os.rename(pending, temporary)
                    raise ValueError('workspace marker changed during release: ' + str(path))
                os.rename(pending, temporary)
                prior = max(root_before[4:6])
                if own and own.stamp == before and own.root_stamp == root_before:
                    prior = own.root_activity
                same_root = (root_written and stage_parent_identity(root_before) == stage_parent_identity(root_written))
                root_event = observed_events.get(root_fd)
                if same_root and (prior_events or root_event is None or root_event.fflags != select.KQ_NOTE_WRITE
                                  or root_event.flags & select.KQ_EV_ERROR or root_written[4] != root_written[5]
                                  or root_entries is None or root_entries != release_root_entries(root_fd, path.name)):
                    # The exchange can overwrite directory metadata changes.
                    # Keep ordinary activity whenever its provenance is uncertain.
                    prior = max(prior, *root_written[4:6])
                OWN_MARKER_WRITES[path] = MarkerWrite(written, root_written if same_root else None, prior)


def newest_activity(item, before, marker, install_authority=None):
    marker_path = item / WORKSPACE_MARKER
    if marker_path not in before:
        marker_path = next((path for path in before
                            if path.name.casefold() == WORKSPACE_MARKER and path.parent == item),
                           marker_path)
    write = OWN_MARKER_WRITES.get(marker_path)
    authority = (install_authority or {}).get(str(item), {})
    if isinstance(authority, dict) and authority.get('marker_written_here') is True:
        root_clock = authority.get('root_clock')
        valid_clock = (isinstance(root_clock, dict) and isinstance(root_clock.get('stamp'), list)
                       and type(root_clock.get('activity')) is int and root_clock['activity'] >= 0)
        write = MarkerWrite(tuple(authority['marker_stamp']),
                            tuple(root_clock['stamp']) if valid_clock else None,
                            root_clock['activity'] if valid_clock else 0)

    def observed(path, stamp):
        if path == marker_path:
            return marker_activity_ns(stamp, marker, write.stamp if write else None)
        if path == item and write and before.get(marker_path) == write.stamp and stamp == write.root_stamp:
            return write.root_activity
        return max(stamp[4:6])
    return max(observed(path, stamp) for path, stamp in before.items())


def ticket_released(item):
    """A root released because all its registered tickets ended retires whole (CL-359)."""
    try:
        marker = None if item.is_symlink() else read_marker(item)
    except (OSError, ValueError):
        return False
    return bool(marker and marker['released'] and marker.get('tickets')
                and marker.get('released_for_tickets') == marker['tickets'])


def scratch_roots(sessions):
    """Scratchpads of every session below Checklist and spare-process hosts."""
    return [session / 'scratchpad' for host in children(sessions)
            if 'Checklist' in host.name or 'spare-' in host.name
            for session in children(host)
            if not session.is_symlink() and not (session / 'scratchpad').is_symlink()
            and (session / 'scratchpad').is_dir()]


def ticket_roots(sessions, qualification, session_id):
    """Marked roots in the caller's scratch (two levels) and qualification runs."""
    found = []
    for scratch in scratch_roots(sessions):
        if scratch.parent.name != session_id:
            continue
        for item in children(scratch):
            for path in (item, *children(item)):
                if path.is_dir() and not path.is_symlink() and matching_names(path, WORKSPACE_MARKER):
                    found.append(path)
    found += [item for item in children(qualification)
              if item.is_dir() and not item.is_symlink() and matching_names(item, WORKSPACE_MARKER)]
    return found


def install_release_stamp(root):
    """Bind a release decision to the directory and exact marker inode/version."""
    stamp = path_stamp(root)
    if stamp is None or not stat.S_ISDIR(stamp[2]) or stamp[6] is None:
        return None
    marker = path_stamp(workspace_marker_path(root))
    if marker is None or not stat.S_ISREG(marker[2]) or marker[7] != 1:
        return None
    return {'root_id': [*stamp[:2], stamp[6]], 'marker_stamp': list(marker)}


def legacy_owner_release(marker):
    # d709732 wrote manual releases without ticket disposition or inode proof.
    return (marker['released'] and not marker.keys() & {
        'workspace_identity', 'release_origin', 'released_for_tickets', 'ticket_binding'
    })


def ticket_release_reason(marker, read_status):
    binding = marker.get('ticket_binding')
    if not binding:
        return 'ticket project/identity unresolved; re-mark with --project-id and --ticket-id'
    if read_status is None:
        return 'current ticket status unavailable'
    binding = validate_ticket_binding(binding, marker.get('tickets'))
    tickets = marker['tickets']
    statuses = read_status(tickets)
    if not isinstance(statuses, dict):
        return 'current ticket status unavailable'
    for key in tickets:
        status = statuses.get(key)
        if (not isinstance(status, dict) or status.get('project_id') != binding['project_id']
                or status.get('id') != binding['tickets'][key]):
            return 'project or immutable ticket identity unresolved: ' + key
        category = status.get('status_category')
        if not isinstance(category, str) or category not in FINISHED:
            return 'open or unknown ticket status: ' + key
    return None


def verified_release_status(root, session_id, marker, before, read_status):
    """A confirmed owner release with a fresh check of any registered tickets."""
    legacy = legacy_owner_release(marker)
    if before is None or (not legacy and marker.get('workspace_identity') != before['root_id']):
        return {'action': 'kept', 'reason': 'workspace directory identity unresolved; re-mark before release'}
    owner_release = legacy or (marker['released'] and marker.get('release_origin') == 'owner')
    if not owner_release or marker.get('tickets'):
        if reason := ticket_release_reason(marker, read_status):
            return {'action': 'kept', 'reason': reason}
    if before != install_release_stamp(root):
        raise ValueError('workspace registration changed during ticket status check')
    if marker['released']:
        return {'action': 'already_released', 'authority': before}
    write_marker(root, session_id, release=True, released_for_tickets=marker['tickets'], expected_authority=before)
    authority = install_release_stamp(root)
    published = read_marker(root)
    write = OWN_MARKER_WRITES.get(workspace_marker_path(root))
    if (authority is None or authority['root_id'] != before['root_id']
            or authority != install_release_stamp(root) or not published or not published['released']
            or published.get('ticket_binding') != marker['ticket_binding'] or published.get('release_origin') != 'ticket'
            or not write or tuple(authority['marker_stamp']) != write.stamp):
        raise ValueError('workspace release changed before issuance')
    if write.root_stamp:
        authority['root_clock'] = {'stamp': list(write.root_stamp), 'activity': write.root_activity}
    return {'action': 'released', 'reason': 'all registered tickets are Done or canceled',
            'authority': {**authority, 'marker_written_here': True}}


def release_finished(roots, session_id, read_status, *, installing=False):
    """Release each caller-owned root whose registered tickets are all Done or canceled."""
    failed = False
    for root in roots:
        try:
            before = install_release_stamp(root) if installing else None
            marker = read_marker(root)
            if not marker or marker['session_id'] != session_id:
                continue
            tickets = marker.get('tickets')
            report = {'path': str(root), 'tickets': tickets or []}
            if installing:
                report.update(verified_release_status(root, session_id, marker, before, read_status))
            elif marker['released']:
                report.update(action='already_released')
            elif not tickets:
                report.update(action='kept', reason='no ticket registered; re-mark with --ticket or release by hand')
            else:
                statuses = read_status(tickets)
                unfinished = [key for key in tickets if statuses.get(key) not in FINISHED]
                if unfinished:
                    report.update(action='kept', reason='open or unknown ticket status: ' + ', '.join(unfinished))
                else:
                    write_marker(root, session_id, release=True, released_for_tickets=tickets)
                    report.update(action='released',
                                  reason='all tickets Done or canceled; the whole folder retires at the next apply')
        except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as error:
            report = {'path': str(root), 'action': 'kept_error', 'reason': str(error)}
            failed = True
        print(json.dumps(report, sort_keys=True), flush=True)
    return 1 if failed else 0


def cli_status_reader(cli, repo, project_id=None, timeout=60, *, identity=False):
    """Read-only ticket statuses through the installed CLI, with cwd at the project folder."""
    from cleanup_service_wait import CLICallError, StatusRefusal
    project = project_id
    resolved = False
    def call(method, arguments):
        try:
            result = subprocess.run([str(cli), 'call', method, json.dumps(arguments)], cwd=repo,
                                    stdin=subprocess.DEVNULL, capture_output=True, text=True, check=True,
                                    timeout=timeout() if callable(timeout) else timeout)
        except subprocess.CalledProcessError as error:
            # Keep the CLI's own code and text: the installer log must show them (CL-372).
            raise CLICallError(error.returncode, [str(cli), 'call', method], error.output, error.stderr) from error
        return json.loads(result.stdout)['data']
    def read(keys):
        nonlocal project, resolved
        if not resolved and (identity or not project):
            projects = call('project_resolve', {'workspace_path': str(repo)})['projects']
            known = {p['id'] for p in projects}
            if project and project not in known:
                raise StatusRefusal('PROJECT_SCOPE_MISMATCH', 'project does not own the registered workspace')
            if not project and len(known) != 1:
                raise StatusRefusal('PROJECT_SCOPE_AMBIGUOUS', 'project scope ambiguous; supply --project-id')
            project = project or next(iter(known))
            resolved = True
        result = {}
        for key in keys:
            data = call('task_get', {'project_id': project, 'key': key})
            if data.get('key') != key:
                raise StatusRefusal('WRONG_TICKET', 'task_get returned another ticket for ' + key)
            result[key] = (data if identity else data.get('status_category'))
        return result
    return read


def du_sizes(paths, *, strict=False):
    """Allocated sizes from one du call (no hashing); missing roots are absent."""
    existing = [path for path in paths if (path_stamp(path) is not None if strict else os.path.lexists(path))]
    if not existing:
        return {}
    result = subprocess.run(['/usr/bin/du', '-sk', *map(str, existing)], capture_output=True, text=True)
    sizes = {}
    for line in result.stdout.splitlines():
        kilobytes, _, name = line.partition('\t')
        if kilobytes.isdigit():
            sizes[Path(name)] = int(kilobytes) * 1024
    if strict and (result.returncode or set(existing) != sizes.keys()):
        raise OSError('allocated size inspection incomplete: ' + (result.stderr.strip() or str(existing)))
    return sizes


def background_sizes(groups, workers=16, chunk=16, targets=(), target_split=0, *, strict=False):
    """Share one allocated-size scan between held rows and the size report."""
    from cleanup_sizes import background_sizes as shared_sizes
    reader = (lambda paths: du_sizes(paths, strict=True)) if strict else du_sizes
    return shared_sizes(groups, targets, size_reader=reader, workers=workers, chunk=chunk,
                        target_split=target_split)


def storage_groups(sessions, qualification, repo):
    return {'scratch': scratch_roots(sessions), 'evidence': [repo / '.local/evidence'],
            'build': [repo / '.local/build'], 'qualification': [qualification]}


def reporting_stage_index():
    try:
        return stage_index(), None
    except StageJournalUnavailable as error:
        # A journal refusal still prevents apply. Directory reporting can continue.
        return {}, str(error)


def session_folders(sessions, session_id=None, *, observed_roots=None, records=None):
    """List outer scratch folders and the independently discovered workers."""
    records = stage_index() if records is None else records
    folders = {}
    roots = scratch_roots(sessions) if observed_roots is None else observed_roots
    directory = ((lambda p: not p.is_symlink() and p.is_dir())
                 if observed_roots is None else is_real_directory)
    for scratch in roots:
        if session_id is not None and scratch.parent.name != session_id:
            continue
        for root in children(scratch):
            if not directory(root):
                continue
            candidates = session_items(root, records)
            if candidates == [root]:
                folders[root] = (recovery_reason(root) if RETIRING_NAME.fullmatch(root.name) else None)
                continue
            folders[root] = 'shared round container; independently checked workspaces have separate rows'
            for entry in children(root):
                if directory(entry):
                    folders[entry] = (None if entry in candidates else
                                      'shared round cache or evidence; retained with the round')
    return folders


def session_storage(sessions, session_id):
    """Size the installing session and flag incomplete filesystem observations."""
    roots = []
    sessions_stamp = path_stamp(sessions)
    namespace = {sessions: sessions_stamp}
    if sessions_stamp is not None and not stat.S_ISDIR(sessions_stamp[2]):
        raise ValueError('session scratch parent is not a directory')
    if sessions_stamp is not None:
        for host in sorted(sessions.iterdir()):
            if 'Checklist' not in host.name and 'spare-' not in host.name:
                continue
            # Keep the parent observations and absent paths as well as found
            # roots. Another host or caller scratchpad can appear during du.
            for directory in (host, host / session_id, host / session_id / 'scratchpad'):
                stamp = namespace[directory] = path_stamp(directory)
                if stamp is None or not stat.S_ISDIR(stamp[2]):
                    break
            else:
                roots.append(directory)
    records, reason = reporting_stage_index()
    folders = session_folders(sessions, session_id, observed_roots=roots, records=records)
    expected = {path: path_stamp(path) for path in folders}
    sizer = background_sizes({'scratch': roots}, targets=folders, target_split=2, strict=True)
    root_sizes, folder_sizes = sizer(roots), sizer(folders)
    # Recheck discovery ancestors last, after the measured folders.
    if (root_sizes.keys() != set(roots) or folder_sizes.keys() != folders.keys()
            or not all(expected.values()) or not stamps_match(expected)
            or not stamps_match(dict(reversed(namespace.items())))):
        changed = 'session scratch changed during size inspection'
        reason = changed if reason is None else f'{changed}. {reason}'
    return {'session_scratch_bytes': sum(root_sizes.values()),
            'complete': reason is None, 'reason': reason,
            'folders': [{'path': str(path), 'bytes': size, 'reason': folders[path]}
                        for path, size in sorted(folder_sizes.items(), key=lambda pair: (-pair[1], pair[0]))
                        if size > LARGE_FOLDER_BYTES]}


def mark_command(path, sessions, qualification, repo, session_id):
    command = shlex.join([sys.executable, str(Path(__file__).resolve()), '--mark', str(path),
                          '--purpose', 'persistent scratch workspace', '--session-id', session_id,
                          '--sessions-root', str(sessions), '--qualification-root', str(qualification),
                          '--repo', str(repo)])
    return command + ' --ticket "${CHECKLIST_TICKET:?set the owning ticket key}"'


def report_unmarked(sessions, qualification, repo, session_id, *, containers_only=False):
    records, journal_error = reporting_stage_index()
    folders = session_folders(sessions, session_id, records=records)
    if containers_only and journal_error is None:
        folders = {path: reason for path, reason in folders.items() if reason}
    else:
        folders.update({path: None for path in children(qualification)
                        if not path.name.startswith('.') and path.is_dir() and not path.is_symlink()})
    for path, retained in folders.items():
        try:
            if read_marker(path) is not None:
                continue
            newest, size = tree_summary(path)
        except (OSError, ValueError):
            continue  # Candidate planning reports unreadable roots.
        if size <= LARGE_FOLDER_BYTES:
            continue
        print(json.dumps({'action': 'unmarked_folder', 'path': str(path), 'total_bytes': size,
                          'age_seconds': max(0, time.time() - newest / 1e9),
                          'mark_command': mark_command(path, sessions, qualification, repo, session_id),
                          'reason': retained or journal_error or 'workspace has no owner marker'}), flush=True)


def storage_report(groups, budget_bytes, sizer=None):
    """Print one size line per run and warn loudly above the budget."""
    sizer = sizer or du_sizes
    totals = {label: sum(sizer(list(paths)).values()) for label, paths in groups.items()}
    total = sum(totals.values())
    report = {'action': 'size_report', 'groups': totals, 'total_bytes': total,
              'budget_bytes': int(budget_bytes), 'over_budget': total > budget_bytes,
              'size_method': 'du -sk (allocated bytes)', **trash_usage(groups.get('build', ())),
              'trash_note': 'bytes moved to the Trash stay on disk until the owner empties the Trash'}
    print(json.dumps(report, sort_keys=True), flush=True)
    if total > budget_bytes:
        print('WARNING: CLEANUP BUDGET EXCEEDED: scratch, evidence, build and qualification folders use '
              f'{total / 1e9:.1f} GB, above the {budget_bytes / 1e9:.0f} GB budget. Run --release-done, '
              'then apply cleanup at this round boundary.', file=sys.stderr, flush=True)
    return report


TRASH_UNCOVERED_ROUTES = (
    'standalone build, evidence, slot, and bundle retirement',
)


def install_trash_receipts(build_roots, cleanup_log, cleanup_attempt):
    """Read recorded build and obsolete bundle moves from retained install logs."""
    roots = {Path(root) for root in build_roots}
    if cleanup_log is not None:
        capture = cleanup_log.parent
        build = capture.parent
        # An independently staged capture has its own build root. Only the
        # explicit install log can add that root to this reporting scope.
        if (cleanup_log.is_absolute() and cleanup_log.name == 'post-install-cleanup.jsonl'
                and re.fullmatch('[0-9a-f]{64}', capture.name) and build.name == 'build'
                and build.parent.name == '.local'
                and all(is_real_directory(path) for path in (build.parent, build, capture))):
            roots.add(build)
    logs = {path for root in roots for capture in children(root)
            if not capture.is_symlink() and capture.is_dir()
            and re.fullmatch('[0-9a-f]{64}', capture.name)
            for path in [capture / 'post-install-cleanup.jsonl']
            if os.path.lexists(path)}
    if cleanup_log is not None:
        logs.add(cleanup_log)
    records = {}
    incomplete = []
    for log in sorted(logs):
        try:
            fd = os.open(log, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
            with os.fdopen(fd, 'r', errors='replace') as stream:
                if not owned_regular(stream.fileno()):
                    raise ValueError('receipt log is not a caller-owned regular file')
                build_status, bundle_status = None, None
                for line in stream:
                    try:
                        row = json.loads(line)
                    except ValueError:
                        continue
                    if not isinstance(row, dict):
                        continue
                    if (row.get('action') == 'post_install_build_finished'
                            and row.get('attempt') == cleanup_attempt):
                        build_status = row.get('status')
                    elif (row.get('action') == 'post_install_bundle_finished'
                            and row.get('attempt') == cleanup_attempt):
                        bundle_status = row.get('status')
                    elif cleanup_attempt is None and row.get('action') == 'post_install_build':
                        outcome = row.get('build_cleanup')
                        build_status = int(not isinstance(outcome, dict) or outcome.get('status') != 'ok')
                    action = row.get('action')
                    if (action not in {'trashed', 'post_install_bundle_trashed'}
                            or not isinstance(row.get('path'), str)
                            or not isinstance(row.get('trash'), str)):
                        continue
                    source, destination = Path(row['path']), Path(row['trash'])
                    if not source.is_absolute() or not destination.is_absolute():
                        continue
                    if action == 'trashed':
                        if not any(root in source.parents for root in roots):
                            continue
                    elif (not source.name.startswith('.Checklist-') or not source.name.endswith('.app')
                          or (source.parent != Path('/Applications')
                              and not os.environ.get('CHECKLIST_TRASH_DIR'))):
                        continue
                    records[destination] = row
                if log == cleanup_log:
                    if build_status is None:
                        incomplete.append('background build cleanup has not reported completion')
                    elif build_status != 0:
                        incomplete.append('background build cleanup reported an incomplete attempt')
                    if cleanup_attempt is not None:
                        if bundle_status is None:
                            incomplete.append('same-install bundle retirement has not reported completion')
                        elif bundle_status != 0:
                            incomplete.append('same-install bundle retirement reported an incomplete attempt')
        except (OSError, ValueError) as error:
            incomplete.append(f'install cleanup receipts unreadable at {log}: {error}')
    return records, incomplete


def known_trash_parent(parent):
    test_trash = os.environ.get('CHECKLIST_TRASH_DIR')
    if test_trash is not None:
        return bool(test_trash) and parent == Path(test_trash).expanduser().resolve()
    if parent == Path.home().resolve() / '.Trash':
        return True
    volume = parent.parent.parent
    return (parent.name == str(os.getuid()) and parent.parent.name == '.Trashes'
            and (volume == Path('/') or volume.parent == Path('/Volumes')))


def trash_usage(build_roots=(), *, cleanup_log=None, cleanup_attempt=None):
    """Measure existing recorded destinations and separate unavailable observations."""
    total, unverified, historical_logical, unknown, observed = 0, 0, 0, 0, 0
    install_records, incomplete = install_trash_receipts(build_roots, cleanup_log, cleanup_attempt)
    destinations = {destination: (row.get('trash_identity'), row.get('trash_parent_identity'),
                                  None, True, row.get('bytes'))
                    for destination, row in install_records.items()}
    try:
        records = read_stage_records(include_finished=True)
    except (OSError, ValueError) as error:
        incomplete.append('scratch stage journal unreadable: ' + str(error))
        records = {}
    for record in records.values():
        if isinstance(record.get('destination'), str):
            destinations[Path(record['destination'])] = (
                record['identity'], record.get('destination_parent'), record.get('allocated_bytes'),
                record['state'] == 'finished' and record.get('trash_confirmed') is True, None)

    for path, (identity, recorded_parent, allocated, confirmed, logical) in destinations.items():
        if not path.is_absolute() or not known_trash_parent(path.parent):
            unknown += 1
            continue
        try:
            parent = stage_parent_identity(path_stamp(path.parent))
            if parent is None or (recorded_parent is not None and parent != recorded_parent):
                raise ValueError('Trash parent identity could not be verified')
            stamp = path_stamp(path)
            if stamp is None:
                observed += 1
                continue
            if not isinstance(identity, list) or len(identity) != 4 or identity[3] is None:
                raise ValueError('Trash receipt has no verifiable destination identity')
            if stage_identity(stamp) != identity:
                observed += 1
                continue
            measured = du_sizes([path], strict=True)
            if (path not in measured or path_stamp(path) != stamp
                    or stage_parent_identity(path_stamp(path.parent)) != parent):
                raise ValueError('Trash destination changed during sizing')
            total += measured[path]
            observed += 1
        except (OSError, ValueError):
            unknown += 1
            if confirmed and type(allocated) is int and allocated >= 0:
                unverified += allocated
            if confirmed and type(logical) is int and logical >= 0:
                historical_logical += logical
    if unknown:
        incomplete.append('some recorded Trash destinations could not be measured')
    current_usage = 'unknown' if incomplete and not observed else 'partial'
    for route in TRASH_UNCOVERED_ROUTES:
        incomplete.append(f'{route} receipts are outside this ledger')
    return {'trash_bytes': total if current_usage != 'unknown' else None,
            'trash_verified_bytes': total, 'trash_unverified_bytes': unverified,
            'trash_unverified_logical_bytes': historical_logical, 'trash_unknown_entries': unknown,
            'trash_coverage': {'status': 'incomplete', 'reasons': incomplete,
                               'current_usage': current_usage,
                               'uncovered_routes': list(TRASH_UNCOVERED_ROUTES)}}


def observe_source_absence(paths):
    result = {}
    for source in paths:
        try:
            Path(source).lstat()
        except FileNotFoundError:
            result[source] = True
        except OSError:
            result[source] = None
        else:
            result[source] = False
    return result


def reconcile_install_trash(run_id, announced=()):
    """Recover this invocation's moves when its child stopped before reporting."""
    moves, unresolved, settled = [], [], {}
    announced = set(announced)
    for record in read_stage_records(include_finished=True).values():
        if record.get('run_id') != run_id:
            continue
        finished = record['state'] == 'finished'
        if record['nonce'] in announced:
            settled[record['nonce']] = 'settled' if finished else 'pending'
            continue
        byte_count = record.get('logical_bytes')
        if type(byte_count) is not int or byte_count < 0 or not isinstance(record.get('destination'), str):
            continue
        source = Path(record['source'])
        staged = source.with_name(record['name'])
        destination = Path(record['destination'])
        move = {'source': str(source), 'trash': str(destination), 'bytes': byte_count,
                'nonce': record['nonce']}
        try:
            source_stamp = path_stamp(source)
            staged_stamp = path_stamp(staged)
            if matches_stage_identity(source_stamp, record) and staged_stamp is None:
                continue
            if staged_stamp is not None:
                move.update(staged_path=str(staged), staged_identity=stage_identity(staged_stamp),
                            staged_matches_intent=(matches_stage_identity(staged_stamp, record)
                                and stage_parent_identity(path_stamp(staged.parent)) == record.get('source_parent')))
            receipt_confirmed = finished and record.get('trash_confirmed') is True
            proof = StageSettlement(record, destination, 'finished', 'finished')
            confirmed = receipt_confirmed or fresh_stage_settlement(proof) is not None
            if confirmed:
                moves.append({**move, 'reconciled_from_journal': True, 'durability': 'unknown',
                              'journal_state': 'settled' if finished else 'pending'})
                continue
            reason = 'native rename result and current destination are unverified'
        except (OSError, ValueError) as error:
            reason = 'could not verify the interrupted retirement: ' + str(error)
        unresolved.append({**move, 'reason': reason})
    return {'moves': moves, 'unresolved': unresolved, 'journal_states': settled,
            'source_absence': observe_source_absence(move['source'] for move in moves)}


def check_mark_budget(sessions, qualification, repo, installed_info, session_id, budget_bytes, keep=()):
    groups = storage_groups(sessions, qualification, repo)
    folders = session_folders(sessions)
    folders.update({path: None for folder in [qualification, *groups['build'], *groups['evidence']]
                    for path in children(folder) if path.is_dir() and not path.is_symlink()})
    sizer = background_sizes(groups, targets=folders, target_split=2, strict=True)
    total = sum(sum(sizer(paths).values()) for paths in groups.values())
    if total <= budget_bytes:
        return None

    scoped = dict(candidates(sessions, qualification, session_id))
    holds, retained = None, []
    try:
        fingerprint, previous, _ = installation_observation(installed_info)
    except (OSError, ValueError) as error:
        holds = str(error)
    for path, size in sorted(sizer(folders).items(), key=lambda pair: (-pair[1], pair[0])):
        reason = folders[path]
        if reason is None and path in scoped:
            if holds is None:
                round_holds = shared_round_holds(shared_rounds(scoped.items()), fingerprint, previous)
                try:
                    objects, processes = git_objects(repo), running_paths()
                except (OSError, ValueError, subprocess.SubprocessError) as error:
                    holds = str(error)
                else:
                    holds = (round_holds, objects, used_items(processes, scoped))
            if isinstance(holds, str):
                row = held_preview(path, scoped[path], keep, sizer)
                reason = row['reason'] if row else 'retained pending inspection: ' + holds
            else:
                round_holds, objects, used = holds
                try:
                    row = preview_one(path, scoped[path], path in used, fingerprint, keep, time.time(),
                                      session_id, False, objects, sizer, previous=previous,
                                      round_hold=round_holds.get(path.parent), retained_repo=repo)
                    if row['eligible_paths'] == [str(path)]:
                        continue
                    reason = row['reason']
                except (OSError, ValueError, subprocess.SubprocessError) as error:
                    reason = 'retained pending inspection: ' + str(error)
        elif reason is None:
            reason = ('outside caller scratch cleanup scope' if within(path, sessions) or within(path, qualification)
                      else 'retained for checkout build and evidence cleanup')
        retained.append({'path': str(path), 'bytes': size, 'reason': reason})
        if len(retained) == 10:
            break
    return {'action': 'mark_refused', 'code': 'OVER_BUDGET', 'total_bytes': total,
            'budget_bytes': int(budget_bytes), 'retained': retained}


def debug_tree_policy(root, before=None):
    """Check the two SwiftPM debug layouts without following source or cache links."""
    primary = root / '.build'
    alternate = root / 'src/.build'
    observe = before.get if before is not None else path_stamp
    primary_stamp = observe(primary)
    src_stamp = observe(alternate.parent)
    alternate_stamp = observe(alternate) if src_stamp and stat.S_ISDIR(src_stamp[2]) else None

    fields = {'debug_scratch_path': str(primary)}
    if primary_stamp and not stat.S_ISDIR(primary_stamp[2]):
        fields['debug_tree_issue'] = 'canonical debug path must be a real directory: ' + str(primary)
    elif alternate_stamp:
        fields['debug_tree_issue'] = ('noncanonical SwiftPM debug path conflicts with one-tree policy: '
                                      + str(alternate))
    return fields


def worker_debug_path(path, sessions, session_id):
    """Resolve a managed debug path immediately before worker build or test."""
    if path.is_symlink():
        raise ValueError('workspace must be a real scratch directory: ' + str(path))
    root = path.resolve()
    if not within(root, sessions) or scratch_workspace_session(root) != session_id or not root.is_dir():
        raise ValueError('workspace is outside the caller scratch scope: ' + str(root))
    marker = read_marker(root)
    if (not marker or marker['released'] or marker['session_id'] != session_id
            or not marker.get('workspace_identity') or marker['workspace_identity'] != workspace_identity(root)):
        raise ValueError('a current held workspace marker is required: ' + str(root))
    src_stamp = path_stamp(root / 'src')
    if src_stamp and not stat.S_ISDIR(src_stamp[2]):
        raise ValueError('workspace source path must be a real directory: ' + str(root / 'src'))
    layout = debug_tree_policy(root)
    if issue := layout.get('debug_tree_issue'):
        raise ValueError(issue)
    return layout['debug_scratch_path']


def held_preview(item, kind, keep, sizer=None):
    """Preview a held root from its marker and a du size: no inventory or hashing."""
    if item.is_symlink():
        return None
    try:
        marker = read_marker(item)
    except (OSError, ValueError):
        return None
    if any(overlap(item, path) for path in keep):
        reason = 'explicitly retained qualified copy or persistent build slot'
    elif marker and not marker['released']:
        reason = 'persistent workspace marker; retained: ' + str(item)
    else:
        return None
    size = (sizer or du_sizes)([item]).get(item, 0)
    return {'path': str(item), 'kind': kind, 'action': 'preview', 'reason': reason,
            **(debug_tree_policy(item) if kind != 'qualification' and item.is_dir() else {}),
            'total_bytes': size, 'kept_bytes': size, 'build_bytes': 0, 'git_redundant_source_bytes': 0,
            'qualification_bytes': 0, 'reasons': {reason: size}, 'retained_legacy_paths': [],
            'size_method': 'du -sk (allocated bytes)',
            'tickets': (marker or {}).get('tickets', []), 'eligible_paths': [], 'planned_move_count': 0}


def released_by(root, session_id=None):
    try:
        marker = read_marker(root)
        return bool(marker and marker['released'] and
                    (session_id is None or marker['session_id'] == session_id))
    except (OSError, ValueError):
        return False


def in_scope(item, kind, session_id, include_released=False):
    if kind in {'session', 'spare'}:
        scratchpad = next((p for p in item.parents if p.name == 'scratchpad'), None)
        if scratchpad is None:
            return False
        owner = scratchpad.parent.name
        return owner == session_id or (include_released and released_by(item, owner))
    # A marked qualification run has no session path: its marker supplies ownership.
    if item.is_symlink():
        return False
    try:
        marker = read_marker(item)
        return marker is None or marker['session_id'] == session_id or (include_released and marker['released'])
    except (OSError, ValueError):
        return False


def private_copy(path, *, allow_build_only=True):
    """Recognize layouts, not names; links never establish a container child."""
    if path.is_symlink() or not path.is_dir():
        return False
    if ((allow_build_only and (path / '.build').is_dir())
            or (path / '.git').exists() or (path / 'src/.git').exists()
            or (path / 'src/Package.swift').is_file()):
        return True
    with os.scandir(path) as entries:
        return any(entry.name.casefold() in BUILD_IDENTITY_NAMES
                   and entry.is_file(follow_symlinks=False) for entry in entries)


def session_items(item, records=None):
    records = stage_index() if records is None else records
    # Inspect just one level into an unmarked container. Loose files and other
    # directories are not cleanup candidates. A marked root keeps its ordinary
    # whole-item protections (including malformed markers failing closed).
    try:
        if (RETIRING_NAME.fullmatch(item.name) or (records and stage_provenance(item, path_stamp(item), records))
                or item.is_symlink() or not item.is_dir()
                or read_marker(item) is not None
                or re.fullmatch(r'ws[a-z]*\d+', item.name) or private_copy(item, allow_build_only=False)):
            return [item]
        entries = children(item)
        copies = [child for child in entries if (child.is_dir() and not child.is_symlink()
                                                 and matching_names(child, WORKSPACE_MARKER))
                  or (child.name not in BUILD_NAMES | {'src'} and not fixture_path(child, item)
                      and private_copy(child))]
        if not copies:
            return [item]
        # Keep the existing split boundary. A recorded stage is an extra
        # candidate only in a container that was already split.
        if records:
            kept = set(copies)
            return [child for child in entries if child in kept or stage_provenance(child, path_stamp(child), records)]
        return copies
    except (OSError, ValueError):
        return [item]


def candidates(sessions, qualification, session_id, include_released=False, *, records=None, owned_qualification=False):
    """Default scope is the caller's session, never another session's idle copies.

    --include-released admits foreign roots only with that session's release.
    Spare items still need their own retained Checklist package in plan().
    """
    records = stage_index() if records is None else records
    for host in children(sessions):
        checklist = 'Checklist' in host.name
        if not checklist and 'spare-' not in host.name:
            continue
        for session in children(host):
            if session.is_symlink() or (session.name != session_id and not include_released):
                continue
            for item in children(session / 'scratchpad'):
                kind = 'session' if checklist else 'spare'
                if in_scope(item, kind, session_id, include_released):
                    # Foreign scope still requires the owner's root release;
                    # container discovery never expands that authorization.
                    for candidate in session_items(item, records) if session.name == session_id else [item]:
                        yield candidate, kind
    for item in children(qualification):
        if (item.is_symlink() or not item.is_dir()
                or (item.name.startswith('.') and not RETIRING_NAME.fullmatch(item.name))):
            continue
        try:
            marker = read_marker(item)
        except (OSError, ValueError):
            yield item, 'qualification'  # Report a malformed marker without moving it.
        else:
            if ((marker is None and not owned_qualification)
                    or (marker and (marker['session_id'] == session_id or
                                    (include_released and marker['released'])))):
                yield item, 'qualification'


def legacy_workspaces(before):
    return [path for path, entry in before.items()
            if re.fullmatch(r'ws[a-z]*\d+', path.name) and stat.S_ISDIR(entry[2])
            and read_marker(path) is None]


def released_ancestor(path, item):
    scratchpad = next((p for p in item.parents if p.name == 'scratchpad'), None)
    owner = scratchpad.parent.name if scratchpad else (read_marker(item) or {}).get('session_id')
    return any(released_by(root, owner) for root in path.parents
               if within(root, item))


def fixture_path(path, item):
    return any(part in {'fixtures', 'tmp', 'release-probe-fixtures'}
               or part.startswith('checklist-clean-scratch-test-')
               for part in path.relative_to(item).parts)


def scratch_workspace_session(root):
    """Find the real enclosing native scratchpad before any nested fixtures."""
    return next((p.parent.name for p in reversed(root.parents) if p.name == 'scratchpad'), None)


def workspace_identity(root):
    """An identity stable across in-volume renames but different on copies."""
    stamp = path_stamp(root)
    if stamp and stat.S_ISDIR(stamp[2]) and stamp[6] is not None:
        return [stamp[0], stamp[1], stamp[6]]
    return None


def fixture_marker_container(item, root, owner, purpose, legacy):
    parts = root.relative_to(item).parts
    if legacy and owner == 'fixture-session':
        if parts == ('fixtures',) and purpose == 'copied test':
            return root
        if (len(parts) == 2 and parts[0] == 'release-probe-fixtures'
                and TICKET.fullmatch(parts[1]) and purpose == 'test'):
            return root.parent
    if purpose != 'test':
        return None
    containers = [path for path in root.parents if path != item and within(path, item)]
    if not legacy:
        return next((path for path in containers if path.name == 'fixtures'
                     or re.fullmatch(r'checklist-clean-scratch-test-[a-z0-9_]{8}', path.name)), None)
    nearest = next((path for path in root.parents if path.name == 'scratchpad'), None)
    if nearest is None or not within(nearest, item) or nearest.parent.name != owner:
        return None
    host = nearest.parent.parent
    if host.name not in {'Fixture-Checklist', '-Users-Fixture-Checklist'} or host.parent.name != 'sessions':
        return None
    return next((path for path in containers if path in host.parents and re.fullmatch(
        r'checklist-(?:v[0-9]+[a-z]+|clean-scratch-test)-[a-z0-9_]{8}', path.name, re.IGNORECASE)), None)


def fixture_session_absent(item, owner):
    scratchpad = next((path for path in reversed(item.parents) if path.name == 'scratchpad'), None)
    if scratchpad is None or scratchpad.parent.name == owner:
        return False
    sessions = scratchpad.parent.parent.parent
    if not is_real_directory(sessions):
        return False
    for host in children(sessions):
        if 'Checklist' not in host.name and 'spare-' not in host.name:
            continue
        if host.is_symlink():
            return False
        if not host.is_dir():
            continue
        try:
            (host / owner).lstat()
        except FileNotFoundError:
            continue
        return False
    return True


def copied_fixture_marker(item, root, marker):
    if root == item:
        return False
    fields = {'version', 'session_id', 'purpose', 'released', 'workspace_identity'}
    owner = marker['session_id']
    if owner not in {'fixture-session', 'fixture-foreign'} or marker['released'] or marker.keys() - fields:
        return False
    identity = marker.get('workspace_identity')
    container = fixture_marker_container(item, root, owner, marker['purpose'], legacy=identity is None)
    if container is None or (container != root and read_marker(container) is not None):
        return False
    if identity is not None:
        actual = workspace_identity(root)
        if actual is None or actual == identity or actual[0] != identity[0]:
            return False
    # A copied or transferred ordinary registration protects the nested tree,
    # including when an identical marker still exists in the original workspace.
    return fixture_session_absent(item, owner)


def workspace_protection(item, before, *, scratch=False):
    # Protect a marked workspace whether it is the scratch item, nested below it,
    # or an ancestor of it. A released outer marker never releases an inner one.
    released = scratch and released_by(item)
    roots = {p.parent for p in before if p.name.casefold() == WORKSPACE_MARKER}
    roots.update(item.parents)
    for root in sorted(roots):
        try:
            marker = read_marker(root)
            if marker and not marker['released']:
                if released and within(root, item) and copied_fixture_marker(item, root, marker):
                    continue
                return 'persistent workspace marker; retained: ' + str(root)
        except (OSError, ValueError):
            return 'invalid/unreadable workspace marker; retained: ' + str(root)
    # Migration guard only: never infer release from the old naming convention.
    for path in legacy_workspaces(before):
        if path == item or not released_ancestor(path, item):
            return 'unmarked legacy persistent workspace; mark before retirement: ' + str(path)
    return None


def installed_fingerprint(path):
    try:
        value = json.loads(path.read_text())['source_fingerprint']
        return value if isinstance(value, str) and re.fullmatch('[0-9a-f]{64}', value) else None
    except (OSError, ValueError, KeyError, TypeError):
        return None


def rollback_directory(installed_info):
    installed_info = installed_info.absolute()
    if (tuple(part.casefold() for part in installed_info.parts[-3:]) == ('contents', 'resources', 'build-info.json')
            and installed_info.parents[2].suffix.casefold() == '.app'):
        return installed_info.parents[3]
    return None


def rollback_receipt(directory):
    bundles = sorted((previous_timestamp(bundle) or '', bundle)
                     for bundle in directory.iterdir()
                     if bundle.name.startswith('.Checklist-previous-') and bundle.suffix == '.app')
    if not bundles:
        return None
    stamp, bundle = bundles[-1]
    if not bundles[0][0] or bundle.is_symlink() or (len(bundles) > 1 and bundles[-2][0] == stamp):
        raise ValueError('previous installed identity unavailable; qualified-copy retention unresolved')
    return bundle / 'Contents/Resources/build-info.json'


def observe_fingerprint(path, expected):
    path = actual_named_path(path.parent, path.name)
    stamp = expected[(path, False)] = path_stamp(path)
    if stamp is None:
        return None
    # Record both the link and the effective receipt. A link farther along the
    # chain can be redirected without changing the first link or old target.
    if stat.S_ISLNK(stamp[2]):
        stamp = expected[(path, True)] = path_stamp(path, follow_symlinks=True)
    return installed_fingerprint(path) if stamp and stat.S_ISREG(stamp[2]) else None


def installation_observation(installed_info):
    """Record receipt metadata and the directory that selects the rollback bundle."""
    expected = {}
    current = observe_fingerprint(installed_info, expected)
    previous = None
    directory = rollback_directory(installed_info)
    if current and directory is not None:
        stamp = expected[(directory, False)] = path_stamp(directory)
        if stamp and stat.S_ISLNK(stamp[2]):
            expected[(directory, True)] = path_stamp(directory, follow_symlinks=True)
        if receipt := rollback_receipt(directory):
            previous = observe_fingerprint(receipt, expected)
            if previous is None:
                raise ValueError('previous installed identity unavailable; qualified-copy retention unresolved')
    return current, previous, expected


def read_build_identity(path):
    descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(descriptor, 'rb') as source:
        if not stat.S_ISREG(os.fstat(source.fileno()).st_mode):
            raise ValueError('not a regular build identity: ' + str(path))
        return source.read()


def build_identity_hold(paths, fingerprint, previous, contents=None):
    for path in paths:
        try:
            data = read_build_identity(path)
            if contents is not None:
                contents[path] = data
            receipt = json.loads(data.decode())
            if not isinstance(receipt, dict):
                raise ValueError('invalid build receipt')
            if path.name.casefold() == WORKSPACE_MARKER and 'source_fingerprint' not in receipt:
                continue
            value = validate_fingerprint(receipt.get('source_fingerprint'))
        except (OSError, ValueError):
            # An unreadable receipt is not proof that a copy is obsolete.
            return 'unreadable build identity; qualified-copy retention unresolved'
        if value == fingerprint:
            return 'qualified copy of latest installed round (matching source fingerprint)'
        if previous is not None and value == previous:
            return 'qualified copy of previous installed round (matching source fingerprint)'
    return None


def capture_json(path):
    value = json.loads(read_build_identity(path))
    if not isinstance(value, dict):
        raise ValueError('invalid build receipt: ' + str(path))
    return value


def is_real_directory(path):
    stamp = path_stamp(path)
    return stamp is not None and stat.S_ISDIR(stamp[2])


def capture_file_hash(path, expected):
    descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(descriptor, 'rb') as source:
        before = metadata_stamp(os.fstat(descriptor))
        if not stat.S_ISREG(before[2]) or before != expected:
            raise ValueError('capture input changed before verification: ' + str(path))
        digest = hashlib.sha256()
        for block in iter(lambda: source.read(1024 * 1024), b''):
            digest.update(block)
        if before != metadata_stamp(os.fstat(descriptor)) or before != path_stamp(path):
            raise ValueError('capture input changed during verification: ' + str(path))
        return digest.hexdigest()


def observe_captured_source(capture, manifest, fingerprint):
    # The installer executes the helper captured with the source. For a cleanup
    # decision, require its audited current bytes and verify the complete tree
    # independently. Unrecognized historical inventory rules keep the copy.
    from build_input_inventory import INPUT_ROOTS, PACKAGE_METADATA

    if manifest.get('schema_version') != 1 or manifest.get('build_id') != fingerprint[:16]:
        return None
    expected_fields = ['inputs', 'toolchain', 'configuration']
    if 'build_scope' in manifest:
        expected_fields.append('build_scope')
    canonical = {field: manifest[field] for field in expected_fields}
    identity = json.dumps(canonical, sort_keys=True, separators=(',', ':')).encode()
    if hashlib.sha256(identity).hexdigest() != fingerprint:
        return None

    source = capture / 'source'
    if not is_real_directory(source):
        return None
    tree = inventory(source)
    inventory_helper = 'script/build_input_inventory.py'
    trusted_helper = Path(__file__).with_name('build_input_inventory.py')
    helper_stamp = tree.get(source / inventory_helper)
    if (helper_stamp is None
            or capture_file_hash(source / inventory_helper, helper_stamp)
            != capture_file_hash(trusted_helper, path_stamp(trusted_helper))):
        return None
    required = {'VERSION', 'Package.swift', 'Package.resolved', 'Sources', 'Resources/AppIcon.icns',
                'Resources/org.checklist.service.plist', 'Resources/org.checklist.coordination.plist'}
    if not all(source / name in tree for name in required):
        return None

    roots = tuple(Path(name) for name in INPUT_ROOTS)
    inputs = []
    for path, stamp in tree.items():
        if stat.S_ISDIR(stamp[2]):
            if path.name.casefold() == '.git':
                return None
            continue
        relative = path.relative_to(source)
        if (not stat.S_ISREG(stamp[2]) or path.name in {'.git', '.DS_Store'}
                or '__pycache__' in relative.parts
                or (relative.parts[0] == 'Packages' and PACKAGE_METADATA.intersection(relative.parts[1:]))
                or not any(within(relative, root) for root in roots)):
            return None
        inputs.append({'path': str(relative), 'size': stamp[3], 'executable': bool(stamp[2] & stat.S_IXUSR),
                       'sha256': capture_file_hash(path, stamp)})
    if sorted(inputs, key=lambda entry: entry['path']) != manifest['inputs']:
        return None
    return tree


STAGE_EXECUTABLES = ('ChecklistApp', 'ChecklistService', 'checklist')
LAUNCH_AGENT_RESOURCES = ('org.checklist.service.plist', 'org.checklist.coordination.plist')


def stage_receipt(path, stamp, manifest):
    receipt = capture_json(path)
    if (receipt.get('schema_version') != 1 or receipt.get('captured_source_verified') is not True
            or receipt.get('source_fingerprint') != manifest['source_fingerprint']
            or receipt.get('build_id') != manifest['build_id']):
        raise ValueError('verification receipt does not identify the stage')
    hashes = receipt['binary_sha256']
    if not isinstance(hashes, dict) or hashes.keys() != set(STAGE_EXECUTABLES):
        raise ValueError('verification receipt lacks the staged binary hashes')
    for digest in hashes.values():
        validate_fingerprint(digest)
    verified = datetime.fromisoformat(receipt['verified_at'])
    if verified.tzinfo is None:
        raise ValueError('verification receipt lacks an absolute verification time')
    return hashes, min(stamp[4], int(verified.timestamp() * 1_000_000_000))


def stage_bundle_inventory(bundle):
    if not is_real_directory(bundle):
        raise ValueError('staged app is missing or was replaced by a link')
    tree = inventory(bundle)
    if any(not (stat.S_ISDIR(stamp[2]) or stat.S_ISREG(stamp[2])) for stamp in tree.values()):
        raise ValueError('staged app has an unsupported entry')
    return tree


def captured_stage_resources(source_root, source, manifest):
    """Map the source resources that the assembler must copy into the app."""
    hashes = {entry['path']: entry['sha256'] for entry in manifest['inputs']}
    resources = Path('Contents/Resources')
    required = {resources / 'AppIcon.icns': hashes['Resources/AppIcon.icns']}
    for name in LAUNCH_AGENT_RESOURCES:
        required[Path('Contents/Library/LaunchAgents') / name] = hashes['Resources/' + name]
    for path, stamp in source.items():
        relative = path.relative_to(source_root)
        if relative.parts and relative.parts[0] in {'skills', 'plugins', 'templates'}:
            required[resources / relative] = None if stat.S_ISDIR(stamp[2]) else hashes[str(relative)]
    return required


def observe_retained_stage(original, manifest, source, hashes, verified_at, local_bundle, local_tree):
    from version import require_installable, verify_bundle

    bundle = actual_named_path(original, 'Checklist.app')
    tree = stage_bundle_inventory(bundle)
    # The installer generates the receipt before publishing the app's root.
    # That rename can change the root ctime without changing the app contents.
    if tree[bundle][4] > verified_at or any(max(stamp[4:6]) > verified_at
                                           for path, stamp in tree.items() if path != bundle):
        return None
    contents = bundle / 'Contents'
    resources, binaries = contents / 'Resources', contents / 'MacOS'
    build_info = actual_named_path(resources, 'build-info.json')
    source_manifest = actual_named_path(resources, 'source-manifest.json')
    if build_info not in tree or source_manifest not in tree:
        return None
    plist = plistlib.loads(read_build_identity(contents / 'Info.plist'))
    if (plist.get('CFBundleIdentifier') != 'org.checklist.app'
            or plist.get('CFBundleExecutable') != 'ChecklistApp'
            or plist.get('CFBundleIconFile') != 'AppIcon' or 'ChecklistInstanceSlot' in plist
            or capture_json(source_manifest) != manifest):
        return None
    info = verify_bundle(bundle)
    require_installable(info)
    if (info['production_version'] != read_build_identity(original / 'source/VERSION').decode().strip()
            or info['signing_identity_sha256'] != manifest['signing_identity_sha256']
            or info['build_number'] != manifest['build_number'] or info['version'] != manifest['version']):
        return None
    required = captured_stage_resources(original / 'source', source, manifest)
    required.update({Path('Contents/MacOS') / name: digest for name, digest in hashes.items()})
    retained_paths = {path.relative_to(bundle): stamp for path, stamp in tree.items()}
    local_paths = {path.relative_to(local_bundle): stamp for path, stamp in local_tree.items()}
    if retained_paths.keys() != local_paths.keys() or not required.keys() <= retained_paths.keys():
        return None
    for relative, stamp in retained_paths.items():
        local_stamp = local_paths[relative]
        if stat.S_IFMT(stamp[2]) != stat.S_IFMT(local_stamp[2]):
            return None
        expects_file = required.get(relative) is not None
        if relative in required and expects_file != stat.S_ISREG(stamp[2]):
            return None
        if not stat.S_ISREG(stamp[2]):
            continue
        if stamp[3] != local_stamp[3] or bool(stamp[2] & stat.S_IXUSR) != bool(local_stamp[2] & stat.S_IXUSR):
            return None
        if relative.parent == Path('Contents/MacOS') and (not stamp[3] or not stamp[2] & stat.S_IXUSR):
            return None
        digest = capture_file_hash(bundle / relative, stamp)
        if (expects_file and digest != required[relative]
                or digest != capture_file_hash(local_bundle / relative, local_stamp)):
            return None
    for name in LAUNCH_AGENT_RESOURCES:
        agent = plistlib.loads(read_build_identity(contents / 'Library/LaunchAgents' / name))
        if (not isinstance(agent, dict) or agent.get('Label') != name.removesuffix('.plist')
                or agent.get('BundleProgram') != 'Contents/MacOS/ChecklistService'):
            return None

    codesign = '/usr/bin/codesign'
    subprocess.run([codesign, '--verify', '--deep', '--strict', str(bundle)],
                   capture_output=True, check=True, timeout=20)
    teams = set()
    for path in (bundle, binaries / 'ChecklistService', binaries / 'checklist'):
        result = subprocess.run([codesign, '-d', '--verbose=4', str(path)],
                                capture_output=True, check=True, text=True, timeout=20)
        match = re.search(r'^TeamIdentifier=(.+)$', result.stderr, re.MULTILINE)
        teams.add(match.group(1) if match else None)
    profile = manifest['signing_profile']
    if len(teams) != 1 or profile not in {'ad-hoc', 'certificate'}:
        return None
    if profile == 'certificate' and teams.intersection({None, 'not set'}):
        return None
    return tree | local_tree


def original_capture_available(capture, name, checkout, repo, evidence):
    """Establish that a matching complete capture survives in the retained checkout."""
    if repo is None or checkout == repo or not re.fullmatch(r'[0-9a-f]{64}', name):
        return False
    original = repo / '.local/build' / name
    try:
        local_manifest = read_build_identity(evidence['capture-manifest.json'])
        manifest = json.loads(local_manifest)
        if not isinstance(manifest, dict) or manifest.get('source_root') != str(repo):
            return False
        fingerprint = validate_fingerprint(manifest.get('source_fingerprint'))
        if name != fingerprint:
            return False
        parents = (repo, original.parent.parent, original.parent, original)
        retained = {path: path_stamp(path) for path in parents}
        if not all(stamp and stat.S_ISDIR(stamp[2]) for stamp in retained.values()):
            return False
        original_manifest = actual_named_path(original, 'capture-manifest.json')
        retained[original_manifest] = path_stamp(original_manifest)
        if read_build_identity(original_manifest) != local_manifest:
            return False
        source = observe_captured_source(original, manifest, fingerprint)
        if source is None:
            return False
        retained.update(source)
        if OWNER_RECORD in evidence:
            owner_path = original / OWNER_RECORD
            retained[owner_path] = path_stamp(owner_path)
            local_owner = read_owner_record(capture)
            original_owner = read_owner_record(original)
            if (local_owner is None or original_owner is None or local_owner['kind'] != 'build'
                    or original_owner['kind'] != 'build'
                    or not set(local_owner['tickets']).issubset(original_owner['tickets'])):
                return False
        if evidence.keys() & {'build-verification.json', 'Checklist.app'}:
            local_receipt = evidence.get('build-verification.json', capture / 'build-verification.json')
            original_receipt = actual_named_path(original, 'build-verification.json')
            for receipt in (original_receipt, local_receipt):
                retained[receipt] = path_stamp(receipt)
            local_hashes, _ = stage_receipt(local_receipt, retained[local_receipt], manifest)
            hashes, verified_at = stage_receipt(original_receipt, retained[original_receipt], manifest)
            if hashes != local_hashes:
                return False
            local_bundle = evidence.get('Checklist.app', capture / 'Checklist.app')
            local_tree = stage_bundle_inventory(local_bundle)
            bundle = observe_retained_stage(original, manifest, source, hashes, verified_at, local_bundle, local_tree)
            if bundle is None:
                return False
            retained.update(bundle)
        # Keep one coherent observation across the source and signature checks.
        return inventory_stamps_match(retained)
    except (OSError, ValueError, TypeError, KeyError, AttributeError, OverflowError, subprocess.SubprocessError):
        # Incomplete or inaccessible evidence keeps the worker's counterpart.
        return False


def worker_lane_provenance(item, before, kind, marker, retained_repo, relocation=None):
    """Classify copies separately from registered or ambiguously located stages."""
    if kind == 'qualification':
        return set(), None
    logical_item = staged_path(item, relocation[1], relocation[0]) if relocation else item
    checkout = logical_item / 'src'
    lane = checkout / '.local/build'
    physical_lane = staged_path(lane, *relocation) if relocation else lane
    if physical_lane not in before or not stat.S_ISDIR(before[physical_lane][2]):
        return set(), None
    stage_files = {OWNER_RECORD, 'build-verification.json', 'Checklist.app'}
    indicators = {name.casefold(): name for name in stage_files | {'capture-manifest.json'}}
    captures = {}
    for path in before:
        name = (relocation[0].name if relocation and path == relocation[1] else path.name).casefold()
        if name in indicators and path.parent.parent == physical_lane:
            evidence = captures.setdefault(path.parent, {})
            key = indicators[name]
            if key in evidence:
                return set(), 'ambiguous build stage identity; retained: ' + str(path.parent)
            evidence[key] = path
    copies = set()
    reason = None
    for capture, evidence in captures.items():
        name = staged_path(capture, relocation[1], relocation[0]).name if relocation else capture.name
        stage_evidence = evidence.keys() & stage_files
        if (not (marker or {}).get('stage') and 'capture-manifest.json' in evidence
                and original_capture_available(capture, name, checkout, retained_repo, evidence)):
            copies.add(capture)
        elif stage_evidence and reason is None:
            reason = 'registered or verified build stage; retained: ' + str(capture)
    return copies, reason


def is_covered_capture_receipt(path, copied_captures, relocation):
    physical_capture = next((copy for copy in copied_captures if within(path, copy)), None)
    if physical_capture is None:
        return False
    if relocation:
        path = staged_path(path, relocation[1], relocation[0])
        capture = staged_path(physical_capture, relocation[1], relocation[0])
    else:
        capture = physical_capture
    relative = tuple(part.casefold() for part in path.relative_to(capture).parts)
    if relative == ('capture-manifest.json',):
        return True
    if (relative[:-1] != ('checklist.app', 'contents', 'resources')
            or relative[-1] not in {'build-info.json', 'source-manifest.json'}):
        return False
    # One verified capture does not cover another nested qualification or stage.
    physical_path = staged_path(path, *relocation) if relocation else path
    try:
        return capture_json(physical_path).get('source_fingerprint') == capture.name
    except (OSError, ValueError):
        return False


def checkout_receipts(item, entries, marker, copied_captures, relocation=None):
    seen = set()
    for path in entries:
        name = (relocation[0].name if relocation and path == relocation[1] else path.name).casefold()
        if name not in BUILD_IDENTITY_NAMES:
            continue
        key = (path.parent, name)
        if key in seen:
            raise ValueError('ambiguous build identity names; retained: ' + str(path.parent))
        seen.add(key)
        if is_covered_capture_receipt(path, copied_captures, relocation):
            continue
        if (name == WORKSPACE_MARKER and (marker or {}).get('released')
                and fixture_path(path.parent, item)):
            nested = read_marker(path.parent)
            if nested is not None and copied_fixture_marker(item, path.parent, nested):
                continue
        yield path


def git_work_hold(before, *, preserve_unknown=False, whole_folder=False):
    git_env = None
    for control, stamp in before.items():
        if control.name.lower() != '.git':
            continue
        # A linked worktree can keep most of its state outside this inventory.
        if not stat.S_ISDIR(stamp[2]):
            return 'linked Git metadata; retained: ' + str(control)

        # Directory-only setup and a generated release marker carry no Git
        # work. The refs, reflogs, object store and index of a populated copy
        # can contain local-only history even when porcelain status is clean.
        prefixes = tuple(os.fspath(control / name) + os.sep
                         for name in ('refs', 'logs', 'objects', 'reftable'))
        has_local_state = whole_folder and (
            any(control / name in before for name in
                ('index', 'packed-refs', 'shallow', 'commondir', 'worktrees'))
            or any(not stat.S_ISDIR(entry[2]) and os.fspath(path).startswith(prefixes)
                   for path, entry in before.items())
        )
        if control / 'HEAD' not in before:
            if preserve_unknown or has_local_state:
                return 'unresolved Git metadata; retained: ' + str(control)
            continue
        if any(control / name in before for name in ('commondir', 'objects/info/alternates')):
            return 'external Git metadata; retained: ' + str(control)
        if git_env is None:
            git_env = {name: value for name, value in os.environ.items() if not name.startswith('GIT_')}
        command = ['git', '--no-optional-locks', '-c', 'core.fsmonitor=false',
                   '-c', 'core.filemode=true', '-c', 'core.trustctime=true', '-c', 'core.checkstat=default',
                   '-C', str(control.parent), '--git-dir=' + str(control), '--work-tree=' + str(control.parent)]
        entries = subprocess.run([*command, 'ls-files', '-v', '-z'], capture_output=True, timeout=30, env=git_env)
        if entries.returncode:
            return 'could not verify Git index; retained: ' + str(control.parent)
        index = entries.stdout.split(b'\0')
        if any(entry[:1].islower() or entry.startswith(b'S ') for entry in index):
            return 'Git index has assume-unchanged or skip-worktree paths; retained: ' + str(control.parent)
        status = [*command, 'status', '--porcelain=v1', '--untracked-files=all', '--ignore-submodules=none']
        marker_name = os.fsencode(WORKSPACE_MARKER)
        if all(entry[2:].lower() != marker_name for entry in index) and read_marker(control.parent):
            status.extend(['--', '.', ':(exclude,top,literal)' + workspace_marker_path(control.parent).name])
        result = subprocess.run(status, capture_output=True, timeout=30, env=git_env)
        if result.returncode:
            return 'could not verify Git worktree; retained: ' + str(control.parent)
        if result.stdout:
            return 'uncommitted Git work; retained: ' + str(control.parent)
        if preserve_unknown:
            return 'Git metadata requires an explicit release; retained: ' + str(control)
        if has_local_state:
            return 'Git history can contain local-only refs, stash or objects; retained: ' + str(control)
    return None


def workspace_boundary(path):
    """Read the directory and marker identities without following either as a link."""
    descriptor = os.open(path, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        identity = metadata_stamp(os.fstat(descriptor))[:2]
        marker_name = actual_name(descriptor, WORKSPACE_MARKER)
        marker = None
        try:
            marker_fd = os.open(marker_name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK,
                                dir_fd=descriptor)
        except FileNotFoundError:
            pass
        else:
            with os.fdopen(marker_fd, 'rb') as source:
                stamp = metadata_stamp(os.fstat(source.fileno()))
                if not stat.S_ISREG(stamp[2]) or stamp[3] > 16384:
                    raise ValueError('invalid excluded workspace marker: ' + os.fspath(path))
                data = source.read(16385)
                if len(data) != stamp[3] or metadata_stamp(os.fstat(source.fileno())) != stamp:
                    raise ValueError('excluded workspace marker changed: ' + os.fspath(path))
                marker = (stamp, data, marker_name)
        try:
            current = metadata_stamp(os.stat(marker_name, dir_fd=descriptor, follow_symlinks=False))
        except FileNotFoundError:
            current = None
        if (current != (marker[0] if marker else None)
                or actual_name(descriptor, WORKSPACE_MARKER) != marker_name
                or (path_stamp(path) or ())[:2] != identity):
            raise ValueError('excluded workspace identity changed: ' + os.fspath(path))
        return identity, marker
    finally:
        os.close(descriptor)


def shared_rounds(items):
    """Record the boundaries of immediate workspace candidates in a split round."""
    rounds = {}
    for item, kind in items:
        parent = item.parent
        if kind in {'session', 'spare'} and parent.name != 'scratchpad' and parent.parent.name == 'scratchpad':
            try:
                boundary = workspace_boundary(item)
                if boundary[1] is None and not private_copy(item):
                    raise ValueError('excluded workspace marker vanished: ' + str(item))
            except (OSError, ValueError) as error:
                boundary = error
            rounds.setdefault(parent, {})[os.fspath(item)] = boundary
    return rounds


def validate_round_workspaces(workspaces):
    for path, expected in workspaces.items():
        if expected is None:
            if path_stamp(path) is not None:
                raise ValueError('original name reappeared before Trash: ' + path)
            continue
        try:
            if isinstance(expected, Exception):
                raise expected
            if workspace_boundary(path) == expected:
                continue
        except (OSError, ValueError) as error:
            raise ValueError('excluded workspace identity changed: ' + path) from error
        raise ValueError('excluded workspace identity changed: ' + path)


def shared_round_listing(folder, workspaces, in_cache):
    """List relevant names, directory entries and receipt paths."""
    names, directory_entries, directories, receipts = set(), set(), [], []
    identity_names = set()
    with os.scandir(folder) as entries:
        for entry in entries:
            if entry.path in workspaces:
                boundary = workspaces[entry.path]
                if boundary is None:
                    raise ValueError('original name reappeared before Trash: ' + entry.path)
                if not entry.is_dir(follow_symlinks=False) or entry.inode() != boundary[0][1]:
                    raise ValueError('excluded workspace identity changed: ' + entry.path)
                continue
            directory = entry.is_dir(follow_symlinks=False)
            cache = entry.name in BUILD_NAMES and directory
            folded = entry.name.casefold()
            identity = folded in BUILD_IDENTITY_NAMES
            if identity:
                if folded in identity_names:
                    raise ValueError('ambiguous shared round identity names; retained: ' + folder)
                identity_names.add(folded)
            if in_cache or cache or identity:
                names.add((entry.name, directory, identity))
            # A new link can lead to a directory. Include it without following it.
            if directory or entry.is_symlink():
                directory_entries.add((entry.name, entry.inode(), directory))
            if directory:
                directories.append((entry.path, in_cache or cache))
            if identity:
                receipts.append(entry.path)
    return names, directory_entries, directories, receipts


def shared_round_receipts(root, workspaces, receipt_bytes):
    """Observe round identity, shared cache directories and shared build receipts."""
    root = os.fspath(root)
    validate_round_workspaces(workspaces)
    pending = [(root, False)]
    walked, tracked = [], {}
    while pending:
        folder, in_cache = pending.pop()
        stamp = path_stamp(folder)
        if stamp is None or not stat.S_ISDIR(stamp[2]):
            if folder == root or in_cache:
                raise ValueError('shared round directory changed: ' + folder)
            continue
        if folder == root or in_cache:
            # Staging a workspace or creating a loose log changes the root timestamps.
            tracked[folder] = stamp[:3] if folder == root else stamp
            yield folder, tracked[folder]
        try:
            names, directory_entries, directories, receipts = shared_round_listing(folder, workspaces, in_cache)
        except FileNotFoundError:
            if folder == root or in_cache:
                raise
            continue
        walked.append((folder, in_cache, names, directory_entries, directories, receipts))
        pending.extend(directories)
        for receipt in receipts:
            stamp = path_stamp(receipt)
            if stamp is None or not stat.S_ISREG(stamp[2]):
                raise ValueError('shared round receipt changed: ' + receipt)
            tracked[receipt] = stamp
            yield receipt, stamp

    # Fail fast on changes already visible after discovery. This observation
    # does not authorize a move. Each directory still needs its closing checks.
    if not inventory_stamps_match(tracked):
        raise ValueError('shared round contents changed during inspection; stopped')

    # A directory can arrive populated. Check names and arrivals before
    # confirming the tracked entries of each directory, with the root last.
    for folder, in_cache, names, directory_entries, directories, receipts in reversed(walked):
        stamp = path_stamp(folder)
        current = None
        if stamp is not None and stat.S_ISDIR(stamp[2]):
            try:
                current = shared_round_listing(folder, workspaces, in_cache)
            except FileNotFoundError:
                pass
        if current is None:
            if folder == root or in_cache:
                raise ValueError('shared round directory changed: ' + folder)
            current_names, current_directories = set(), set()
        else:
            current_names, current_directories, _, _ = current
        # Directory removals still depend on the original receipt/cache checks.
        if current_names != names or not current_directories.issubset(directory_entries):
            raise ValueError('shared round contents changed during inspection; stopped')

        closing_stamps = {receipt: tracked[receipt] for receipt in receipts}
        closing_stamps.update((child, tracked[child]) for child, _ in directories if child in tracked)
        if folder in tracked:
            closing_stamps[folder] = tracked[folder]
        # build_identity_hold read the discovery bytes as it consumed the walk.
        # Read them again before the full post-listing metadata comparison.
        if (any(read_build_identity(Path(receipt)) != receipt_bytes[Path(receipt)] for receipt in receipts)
                or not inventory_stamps_match(closing_stamps)):
            raise ValueError('shared round contents changed during inspection; stopped')
    # Exclusions are root children. Verify them after the root's closing listing.
    validate_round_workspaces(workspaces)


def shared_round_holds(rounds, fingerprint, previous, snapshots=None, contents=None):
    holds = {}
    if fingerprint is None:  # The normal planner already retains every uncertain item.
        return holds

    def receipts(parent, workspaces, receipt_bytes):
        for path, stamp in shared_round_receipts(parent, workspaces, receipt_bytes):
            if snapshots is not None:
                snapshots.setdefault(parent, {})[path] = stamp
            if stat.S_ISREG(stamp[2]):
                yield Path(path)

    for parent, workspaces in rounds.items():
        receipt_bytes = {} if contents is None else contents.setdefault(parent, {})
        try:
            reason = build_identity_hold(receipts(parent, workspaces, receipt_bytes), fingerprint, previous,
                                         receipt_bytes)
        except (OSError, ValueError) as error:
            reason = ValueError('unreadable shared round identity; retained: ' + str(error))
        if reason:
            holds[parent] = reason
    return holds


def git_metadata_path(parts):
    return any(part.casefold() == '.git' for part in parts)


def independent_stage_debug_tree(item, before, kind, marker, relocation=None):
    """Prove the alternate cache is separate from the data the workspace keeps."""
    if kind == 'qualification' or not marker or not (marker['released'] and marker.get('stage')):
        return None
    original = item / 'src/.build'
    if relocation is not None and relocation[0] != original:
        return None
    duplicate = relocation[1] if relocation is not None else original
    preserved = (item / '.build', item / 'src/.local/build')
    if not all(path in before and stat.S_ISDIR(before[path][2]) for path in (duplicate, *preserved)):
        return None
    for path, stamp in before.items():
        if within(path, duplicate):
            if (path.name.casefold() in {'.git', WORKSPACE_MARKER}
                    or not (stat.S_ISDIR(stamp[2]) or (stat.S_ISREG(stamp[2]) and stamp[7] == 1))):
                return None
        elif stat.S_ISLNK(stamp[2]):
            # A surviving link may depend on the duplicate even though its
            # own entry is outside the cache. Keep ambiguous targets.
            try:
                target = Path(os.path.abspath(path.parent / os.readlink(path)))
                if not within(target, item) or overlap(target, original) or overlap(target, duplicate):
                    return None
                resolved = path.resolve(strict=True)
                if not within(resolved, item) or overlap(resolved, original) or overlap(resolved, duplicate):
                    return None
            except (OSError, RuntimeError):
                return None
    return duplicate


def duplicate_stage_debug_plan(duplicate, before, allocated, fields, counts, legacy):
    """Keep the staging workspace and its primary cache; prune only a plain duplicate."""
    entries = {path: stamp for path, stamp in before.items() if within(path, duplicate)}
    size = sum(stamp[3] for stamp in entries.values() if stat.S_ISREG(stamp[2]))
    kept = fields['total_bytes'] - size
    why = 'duplicate SwiftPM debug tree'
    reason = 'release lane and primary SwiftPM debug tree retained for a stage workspace'
    return {**fields, **counts, 'build_bytes': size, 'kept_bytes': kept, 'reason': reason,
            'reasons': {reason: kept, why: size}, 'retained_legacy_paths': [str(path) for path in legacy],
            'planned_move_count': 1, 'move_bytes': {duplicate: size},
            'move_allocated_bytes': ({duplicate: sum(allocated[path] for path in entries)}
                                     if allocated is not None else {}),
            'moves': [duplicate], 'inventory': before}


def plan(item, kind, objects, processes, fingerprint, keep=(), now=None, exhaustive=False,
         *, previous=None, round_hold=None, records=None, measure_blocks=False, retained_repo=None,
         install_authority=None):
    """exhaustive=True skips the item-wide-hold shortcut (tests prove both agree)."""
    allocated = {} if measure_blocks else None
    before = inventory(item, allocated=allocated)
    below_item = os.fspath(item).rstrip('/') + '/'
    def relative_parts(path):
        """path.relative_to(item).parts from the path text (CL-376 speed: no pathlib parse per file)."""
        text = os.fspath(path)
        if text.startswith(below_item):
            return tuple(text[len(below_item):].split('/'))
        return path.relative_to(item).parts
    legacy = legacy_workspaces(before)
    files = {path: entry for path, entry in before.items() if not stat.S_ISDIR(entry[2])}
    size = sum(entry[3] for entry in files.values())
    lane = item / 'src/.local/build'
    has_worker_lane = kind != 'qualification' and lane in before and stat.S_ISDIR(before[lane][2])
    is_directory = stat.S_ISDIR(before[item][2])
    unreadable_marker = False
    try:
        marker = read_marker(item) if is_directory else None
    except (OSError, ValueError):
        marker = None  # workspace_protection below reports the invalid marker
        unreadable_marker = True
    now = time.time() if now is None else now
    activity = newest_activity(item, before, marker, install_authority)
    age = max(0, now - activity / 1e9)
    unmarked = is_directory and marker is None and not unreadable_marker
    idle = unmarked and age >= UNMARKED_AGE_SECONDS
    reason = None
    debug_duplicate = None
    # A root released for ended tickets retires whole: no per-file hashing (CL-359).
    ticket_retire = ticket_released(item)
    released_retire = released_by(item)
    retire_run = kind == 'qualification' and bool((marker or {}).get('source_fingerprint'))
    whole = retire_run or released_retire or idle
    # A previous partial move may have staged a child before this tree
    # was marked or released. The current plan cannot rule out that history.
    records = stage_index() if records is None else records
    recovery = pending_recovery(item, before.items(), records)
    if recovery:
        reason = recovery_reason(recovery['recovery_path'])
    elif item.is_symlink():
        reason = 'symbolic link; never followed'
    elif stat.S_ISREG(before[item][2]):
        reason = 'loose file at scratch root; retained'
    elif kind == 'spare' and not ticket_retire and not any(
        path.name == 'Package.swift' and stat.S_ISREG(entry[2]) and
        blob_id(path) in objects and b'"Checklist"' in path.read_bytes()
        for path, entry in files.items()
    ):
        reason = 'spare item has no retained Checklist package identity'
    elif any(overlap(item, path) for path in keep):
        reason = 'explicitly retained qualified copy or persistent build slot'
    elif protection := workspace_protection(item, before, scratch=True):
        reason = protection
    elif install_authority is not None and (protection := nested_install_hold(
            item, before, (marker or {}).get('session_id'), install_authority)):
        reason = protection
    elif fingerprint is None:
        reason = 'latest installed identity unavailable; qualified-copy retention unresolved'
    elif (kind == 'qualification' and (marker or {}).get('source_fingerprint') == fingerprint):
        reason = 'qualified copy of latest installed round (matching root source fingerprint)'
    elif (kind == 'qualification' and previous is not None
          and (marker or {}).get('source_fingerprint') == previous):
        reason = 'qualified copy of previous installed round (matching root source fingerprint)'
    elif isinstance(round_hold, ValueError):
        raise round_hold
    elif round_hold:
        reason = round_hold
    else:
        copies, stage_hold = worker_lane_provenance(item, before, kind, marker, retained_repo)
        receipts = checkout_receipts(item, before, marker, copies)
        debug_duplicate = independent_stage_debug_tree(item, before, kind, marker)
        if debug_duplicate is not None and any(overlap(path, debug_duplicate) for path in legacy):
            debug_duplicate = None
        if debug_duplicate is not None:
            # The only selected path is the alternate debug cache. Keep the
            # release lane intact and still check every receipt outside it.
            receipts = (path for path in receipts if not within(path, lane))
            stage_hold = None
        reason = build_identity_hold(receipts, fingerprint, previous) or stage_hold
    if not reason and any(within(path, item) for path in processes):
        reason = 'running process uses this item'
    if not reason and age <= QUIET_SECONDS:
        reason = 'files or directories changed in the last 45 minutes'
    if not reason and kind == 'qualification' and unmarked and not idle:
        reason = 'unmarked qualification run has not been idle for 7 days'
    if (not reason and unmarked and not idle and item.parent.parent.name == 'scratchpad'
            and (item.parent / '.build').is_dir()):
        reason = 'unmarked child of a shared build round has not been idle for 7 days'
    if not reason:
        reason = git_work_hold(before, preserve_unknown=idle, whole_folder=whole)

    # Explicit root release authorizes whole-folder retirement. Fingerprinted
    # qualification runs keep their additional links/Git guard unless ticket-released.
    if (retire_run or (idle and kind == 'qualification')) and not ticket_retire and not reason and any(
            not stat.S_ISREG(entry[2]) or git_metadata_path(relative_parts(path))
            for path, entry in files.items()):
        reason = 'qualification run contains links, special files or Git metadata; retained'
    fields = {'path': str(item), 'kind': kind, 'total_bytes': size}
    if is_directory and kind != 'qualification':
        fields.update(debug_tree_policy(item, before))
    if unmarked:
        fields.update(unmarked=True, age_seconds=age)
    counts = Counter(build_bytes=0, git_redundant_source_bytes=0, qualification_bytes=0, kept_bytes=0)
    if ticket_retire:
        counts['ticket_bytes'] = 0
    if not reason and (marker or {}).get('stage') and has_worker_lane:
        if debug_duplicate is not None:
            return duplicate_stage_debug_plan(debug_duplicate, before, allocated, fields, counts, legacy)
        reason = 'release lane retained for a stage workspace'
    if reason and not exhaustive:
        # An item-wide hold keeps every file under that one reason and selects no
        # move: the per-file classification below would reach the same result
        # (CL-359 speed; equality covered by test_item_wide_hold_matches_per_file_plan).
        counts['kept_bytes'] = size
        return {**fields, **counts, 'reason': reason,
                'reasons': {reason: size} if files else {},
                'retained_legacy_paths': [str(p) for p in legacy], 'planned_move_count': 0,
                'move_bytes': {}, 'move_allocated_bytes': {}, 'moves': [], 'inventory': before, **recovery}
    if whole and not reason:
        # An owner's root release authorizes one rename of the checked tree.
        # Do not classify/hash its managed objects or split at Git/legacy paths:
        # nested unreleased markers, use, quiet time and installed identity were
        # checked above. Apply revalidates the recorded inventory before that rename.
        category = ('ticket_bytes' if ticket_retire else
                    'qualification_bytes' if retire_run else 'idle_bytes' if idle else 'released_bytes')
        why = ('tickets Done or canceled; released folder retires whole' if ticket_retire else
               'released obsolete qualification run (including copied stores)' if retire_run else
               'unmarked folder idle for at least 7 days; whole folder retires' if idle else
               'owner released workspace; whole folder retires')
        counts[category] = size
        return {**fields, **counts,
                'reason': why, 'reasons': {why: size},
                'retained_legacy_paths': [str(p) for p in legacy], 'planned_move_count': 1,
                'move_bytes': {item: size}, 'moves': [item], 'inventory': before,
                'move_allocated_bytes': {item: sum(allocated.values())} if allocated is not None else {}}
    reasons = Counter()
    removable = set()
    for path, entry in files.items():
        parts = relative_parts(path)
        # Include the item's own name for an item that is itself a build folder.
        components = (item.name,) + parts
        why = reason
        category = 'kept_bytes'
        if not why and any(within(path, root) for root in legacy):
            why = 'unmarked legacy persistent workspace; mark before retirement'
        if not why:
            if ticket_retire:
                category, why = 'ticket_bytes', 'tickets Done or canceled; released folder retires whole'
            elif retire_run:
                category, why = 'qualification_bytes', 'released obsolete qualification run (including copied stores)'
            elif not stat.S_ISREG(entry[2]):
                why = 'link or special file; never followed or moved'
            elif path.name.casefold() == WORKSPACE_MARKER:
                why = 'workspace ownership/release marker retained'
            elif git_metadata_path(components):
                why = 'Git metadata retained; checkout retirement belongs to CL-194'
            elif kind != 'qualification' and parts[:3] == ('src', '.local', 'build'):
                category, why = 'build_bytes', 'rebuildable release lane outside a stage workspace'
            elif any(name in BUILD_NAMES for name in components):
                category, why = 'build_bytes', 'rebuildable build output/cache'
            elif blob_id(path) in objects:
                category, why = 'git_redundant_source_bytes', 'exact bytes held by retained Git history'
            else:
                why = 'bytes not held by retained Git; preserve work, reports and evidence'
        counts[category] += entry[3]
        reasons[why] += entry[3]
        if category != 'kept_bytes':
            removable.add(path)

    # Coalesce only wholly removable subtrees, preserving unknown files/links.
    # Aggregate logical bytes in the same bottom-up pass, including empty
    # directories as zero bytes; never rescan a subtree for each move receipt.
    moves = []
    children_by_parent = {}
    removable_tree, tree_bytes = {}, {}
    lane_boundaries = {item, lane.parent, lane.parent.parent} if has_worker_lane else set()
    for path, entry in reversed(list(before.items())):
        children_by_parent.setdefault(path.parent, []).append(path)
        descendants = children_by_parent.get(path, ())
        tree_bytes[path] = (sum(tree_bytes[p] for p in descendants)
                            if stat.S_ISDIR(entry[2]) else entry[3])
        if allocated is not None and descendants:
            allocated[path] += sum(allocated[p] for p in descendants)
        # Empty folders can accompany an eligible tree, but never override an
        # item-wide hold or remove even empty Git metadata.
        removable_tree[path] = (not reason and not any(within(path, root) for root in legacy)
                                 and (whole or not git_metadata_path((item.name,) + relative_parts(path)))
                                 and path not in lane_boundaries
                                 and all(removable_tree[p] for p in children_by_parent.get(path, []))
                               ) if stat.S_ISDIR(entry[2]) else path in removable
    def select(path):
        entry = before[path]
        if not stat.S_ISDIR(entry[2]):
            if path in removable:
                moves.append(path)
            return
        if removable_tree[path]:
            moves.append(path)
        else:
            for child in sorted(children_by_parent.get(path, [])):
                select(child)
    select(item)
    return {**fields, **counts,
            'reason': reason or 'eligible build/Git bytes only; other bytes retained',
            'reasons': dict(reasons), 'retained_legacy_paths': [str(p) for p in legacy],
            'planned_move_count': len(moves),
            'move_bytes': {path: tree_bytes[path] for path in moves},
            'move_allocated_bytes': {path: allocated[path] for path in moves} if allocated is not None else {},
            'moves': moves, 'inventory': before, **recovery}


def preview_public(decision):
    public = {key: value for key, value in decision.items()
              if key not in {'inventory', 'moves', 'move_bytes', 'move_allocated_bytes'}}
    public['action'] = 'preview'
    public['eligible_paths'] = [str(path) for path in decision['moves']]
    return public


_PREVIEW_OBJECTS = set()


def _set_preview_objects(objects):
    """Process-pool initializer: retained Git object IDs are sent once per worker."""
    global _PREVIEW_OBJECTS
    _PREVIEW_OBJECTS = objects


def preview_one(item, kind, in_use, fingerprint, keep, now, session_id, include_released,
                objects=None, sizer=None, *, previous=None, round_hold=None, records=None, retained_repo=None):
    """One read-only preview decision; module-level so a process pool can run it."""
    # An old --preview is never an executable deletion plan.
    if not in_scope(item, kind, session_id, include_released):
        raise ValueError('workspace ownership/release changed; retained')
    records = stage_index() if records is None else records
    if held := held_preview(item, kind, keep, sizer):
        if item.is_dir() and read_marker(item) is None:
            newest, size = tree_summary(item)
            held.update(unmarked=True, age_seconds=max(0, now - newest / 1e9))
            if size > LARGE_FOLDER_BYTES and held['total_bytes'] <= LARGE_FOLDER_BYTES:
                held.update(total_bytes=size, kept_bytes=size, reasons={held['reason']: size},
                            size_method='logical bytes')
        recovery = pending_recovery(item, recovery_entries(item, records), records)
        if recovery:
            reason = recovery_reason(recovery['recovery_path'])
            held.update(reason=reason, reasons={reason: held['total_bytes']}, **recovery)
        return held
    return preview_public(plan(item, kind, _PREVIEW_OBJECTS if objects is None else objects,
                               [item] if in_use else [], fingerprint, keep, now,
                               previous=previous, round_hold=round_hold, records=records, retained_repo=retained_repo))


def preview_executor(objects, workers=PREVIEW_WORKERS):
    """CLI preview pool: spawned processes give each item plan its own CPU share
    on a loaded host (threads share one interpreter lock). Spawn, not fork:
    background du threads may already run in the parent."""
    import multiprocessing
    from concurrent.futures import ProcessPoolExecutor
    return ProcessPoolExecutor(max_workers=max(1, workers), mp_context=multiprocessing.get_context('spawn'),
                               initializer=_set_preview_objects, initargs=(objects,))


def preview_items(items, objects, used, fingerprint, keep, clock, session_id, include_released,
                  workers=PREVIEW_WORKERS, executor=None, sizer=None, *, previous=None, round_holds=None,
                  records=None, mark_args=None, retained_repo=None):
    """Read-only preview: the same per-item decisions and output order as apply's
    planning, with held-root du sizes and item plans computed in parallel.

    The default pool is threads (tests patch module functions); the CLI passes a
    process pool from preview_executor()."""
    failed = False
    process_pool = executor is not None
    records = stage_index() if records is None else records
    with (executor(objects) if process_pool else ThreadPoolExecutor(max_workers=max(1, workers))) as pool, \
            ThreadPoolExecutor(max_workers=max(1, workers)) as size_pool:
        futures = []
        for item, kind in items:
            round_hold = (round_holds or {}).get(item.parent)
            # Held roots use the very same background size futures as size_report;
            # do not make each process launch a duplicate du of that subtree.
            if sizer is not None and held_preview(item, kind, keep, lambda paths: {}):
                future = size_pool.submit(preview_one, item, kind, item in used, fingerprint, keep, clock(),
                                          session_id, include_released, objects, sizer,
                                          previous=previous, round_hold=round_hold, records=records,
                                          retained_repo=retained_repo)
            else:
                future = pool.submit(preview_one, item, kind, item in used, fingerprint, keep, clock(),
                                     session_id, include_released, None if process_pool else objects,
                                     previous=previous, round_hold=round_hold, records=records,
                                     retained_repo=retained_repo)
            futures.append((item, future))
        for item, future in futures:
            try:
                row = future.result()
                if mark_args and row.get('unmarked') and row['total_bytes'] > LARGE_FOLDER_BYTES:
                    row['mark_command'] = mark_command(item, *mark_args, session_id)
                print(json.dumps(row, sort_keys=True), flush=True)
            except (OSError, ValueError, subprocess.SubprocessError) as error:
                print(json.dumps({'path': str(item), 'action': 'kept_error', 'reason': str(error)}), flush=True)
                failed = True
    return failed


def move_error(decision, error, path=None, stop=False):
    decision['public'].update(action='kept_error', reason=str(error))
    decision['public'].setdefault('errors', []).append(
        {'source': str(path or decision['path']), 'reason': str(error)})
    if stop:
        decision['stopped'] = True


def stop_for_recovery(decision, path, details):
    if not details:
        return False
    decision['public'].update(eligible_paths=[], planned_move_count=0, **details)
    move_error(decision, recovery_reason(details['recovery_path']), path, stop=True)
    return True


def sibling_recovery(path, staged=None):
    siblings = recovery_siblings(path, staged)
    if not siblings:
        return {}
    return recovery_summary(((sibling, path_stamp(sibling)) for sibling in siblings), stage_index())


def late_tree_recovery(item, actual, staged):
    # The final shared walk can take time. A name added underneath the
    # staged candidate changes a directory stamp; rescan for recovery only
    # when needed. The stage currently being retired is our own entry.
    if all(path_stamp(folder) == stamp for folder, stamp in actual.items() if stat.S_ISDIR(stamp[2])):
        return {}
    records = stage_index()
    entries = ((path, stamp) for path, stamp in recovery_entries(item, records) if path != staged)
    return recovery_summary(entries, records)


def relocate_recovery(public, source, destination):
    if 'recovery_path' not in public:
        return
    entries = public.get('recovery_entries', [])
    for details in [public, *entries]:
        original = Path(details['recovery_path'])
        details['recovery_path'] = str(staged_path(original, source, destination))
    public['reason'] = recovery_reason(public['recovery_path'])
    public['errors'][-1]['reason'] = public['reason']


def planned_stage_outcomes(decision, records):
    """Keep proof for descendants until their enclosing rename is confirmed."""
    carried, settled = {}, {}
    if not records:
        return carried, settled
    before = decision['inventory']
    moves = set(decision['moves'])
    linked = linked_stage_identities(before.items(), records)
    for path, stamp in before.items():
        for record, state in matching_stage_intents(path, stamp, records, before.get(path.parent), linked=linked):
            selected = next((parent for parent in (path, *path.parents) if parent in moves), None)
            nonce = record['nonce']
            if selected is None:
                if state in ('restored', 'finished'):
                    settled[nonce] = StageSettlement(record, path, state, state)
            elif selected != path and (state in ('restored', 'finished')
                                       or (state == 'staged' and path.name == record['name'])):
                carried.setdefault(selected, {})[nonce] = path, record, state
    return carried, settled


def stage_completions(decision, path, staged, target, outcome, intents, *, rename_confirmed=False):
    record = intents.get(stage_nonce(staged))
    field = 'destination' if outcome == 'finished' else 'source'
    if record is None or record.get(field) != str(target.absolute()):
        return []
    enclosing = StageSettlement(record, target, outcome, outcome, rename_confirmed=rename_confirmed)
    completed = [(enclosing, (path.parent,) if rename_confirmed else (path.parent, target.parent))]
    for child, prior, expected in decision['carried_stages'].get(path, {}).values():
        relocated = staged_path(child, path, target)
        completed.append((StageSettlement(prior, relocated, expected, outcome, enclosing), ()))
    return completed


def finish_stage_batch(stage_batch, trash, completed, intents):
    for _, path in stage_batch:
        staged = trash.prepared_stages.pop(path, None)
        if staged is not None and (intent := intents.get(stage_nonce(staged))):
            completed.append((StageSettlement(intent, path, 'restored', 'unused'), ()))

    if completed:
        # Finish durability work before refreshing the names for the journal.
        for parent in sorted({parent for _, parents in completed for parent in parents}):
            sync_directory(parent)
        return append_stage_journal(proof for proof, _ in completed) or set()
    return set()


def sync_trash_move(destination):
    try:
        sync_directory(destination.parent)
    except PermissionError as error:
        if error.errno not in (errno.EPERM, errno.EACCES):
            raise
        return False
    return True


def permission_root(item, kind, session_id):
    if kind in {'session', 'spare'}:
        scratchpad = next((p for p in item.parents if p.name == 'scratchpad'), None)
        return scratchpad if scratchpad and scratchpad.parent.name == session_id else None
    marker = read_marker(item)
    owned = marker['session_id'] == session_id if marker else item.lstat().st_uid == os.getuid()
    return item if owned else None


def writable_directory(path, expected, root, modes):
    """Adjust only the selected folder or its parent, with a no-follow identity check."""
    metadata = path.lstat()
    expected_mode = expected[2] if expected else None
    if expected and path in modes:
        expected_mode |= stat.S_IWUSR
    if not stat.S_ISDIR(metadata.st_mode) or (expected and
            (metadata.st_dev, metadata.st_ino, metadata.st_mode) != (*expected[:2], expected_mode)):
        raise ValueError('directory changed before permission adjustment: ' + str(path))
    if metadata.st_mode & stat.S_IWUSR:
        return
    stamp_length = len(expected) if expected is not None else len(metadata_stamp(metadata))
    if expected is not None and metadata_stamp(metadata)[:stamp_length] != expected:
        raise ValueError('directory changed before permission adjustment: ' + str(path))
    if root is None or not within(path, root):
        raise PermissionError('read-only directory outside caller permission scope; retained: ' + str(path))
    # Do not traverse a linked ancestor while adjusting a directory's mode.
    for parent in (path, *path.parents):
        if not stat.S_ISDIR(parent.lstat().st_mode):
            raise ValueError('linked/non-directory permission ancestor: ' + str(parent))
        if parent == root:
            break
    descriptor = os.open(path, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        observed = os.fstat(descriptor)
        if metadata_stamp(observed)[:stamp_length] != metadata_stamp(metadata)[:stamp_length]:
            raise ValueError('directory changed before permission adjustment: ' + str(path))
        # Keep the descriptor across the rename. macOS may permit the rename
        # into Trash while refusing to reopen the destination to restore mode.
        modes[path] = (stat.S_IMODE(observed.st_mode), descriptor)
        os.fchmod(descriptor, observed.st_mode | stat.S_IWUSR)
    finally:
        if path not in modes:
            os.close(descriptor)


def restore_modes(modes):
    failure = None
    for mode, descriptor in modes.values():
        try:
            os.fchmod(descriptor, mode)
        except OSError as error:
            failure = failure or error
        finally:
            os.close(descriptor)
    if failure is not None:
        raise failure


def processes_before_move(process_reader, modes):
    if process_reader is running_paths and modes:
        return process_reader(ignore_fds=[descriptor for _, descriptor in modes.values()])
    return process_reader()


def apply_timed_out(deadline):
    return deadline is not None and time.monotonic() >= deadline


def inventory_stamps_match(expected):
    # Check directory stamps after payload entries so a file added during the
    # payload checks can still invalidate its recorded parent.
    directories = {}
    for path, stamp in expected.items():
        if stat.S_ISDIR(stamp[2]):
            directories[path] = stamp
        elif path_stamp(path) != stamp:
            return False
    return all((path_stamp(path) or ())[:len(stamp)] == stamp
               for path, stamp in reversed(directories.items()))


def validate_workspace_scope(decision, item, keep, session_id, include_released, *, source=None, staged=None):
    original = Path(decision['path'])
    if any(overlap(original, folder) or (staged is not None and overlap(staged, folder)) for folder in keep):
        raise ValueError('explicitly retained qualified copy or persistent build slot')
    markers = decision['markers']
    if staged is not None:
        markers = {staged_path(path, source, staged): stamp for path, stamp in markers.items()}
    if (not in_scope(item, decision['kind'], session_id, include_released)
            or not all(workspace_marker_path(path.parent) == path and path_stamp(path) == stamp
                       for path, stamp in markers.items())):
        raise ValueError('workspace ownership/release changed; stopped')
    if 'install_authority' in decision:
        authority = decision['install_authority']
        check_install_release(item, session_id, authority.get(str(original)))
        reason = nested_install_hold(original, decision['markers'], session_id, authority,
                                     source=source, staged=staged)
        if reason:
            raise ValueError(reason)


def nested_install_hold(item, entries, session_id, authority, *, source=None, staged=None):
    physical_item = staged_path(item, source, staged) if staged is not None else item
    for path in entries:
        root = path.parent
        if path.name.casefold() != WORKSPACE_MARKER or root == item or not within(root, item):
            continue
        physical = staged_path(root, source, staged) if staged is not None else root
        marker = read_marker(physical)
        if marker and copied_fixture_marker(physical_item, physical, marker):
            continue
        try:
            check_install_release(physical, session_id, authority.get(str(root)))
        except (OSError, ValueError):
            return 'nested release authority unresolved; retained: ' + str(root)
    return None


def check_install_release(item, session_id, authority):
    marker = read_marker(item)
    if (not isinstance(authority, dict) or not marker or not marker['released']
            or marker['session_id'] != session_id
            or (not legacy_owner_release(marker) and marker.get('workspace_identity') != authority.get('root_id'))
            or {key: authority.get(key) for key in ('root_id', 'marker_stamp')} != install_release_stamp(item)):
        raise ValueError('verified install release or workspace identity changed; retained')


def recheck_move_tickets(decision, source, staged, read_status):
    """Require current status immediately before a ticket-backed move commits."""
    item = Path(decision['path'])
    staged_item = staged_path(item, source, staged)
    checked = {}
    for marker_path, stamp in decision['markers'].items():
        if stamp is None:
            continue
        root = marker_path.parent
        physical = staged_path(root, source, staged)
        marker = read_marker(physical)
        if marker is None:
            raise ValueError('workspace marker disappeared during ticket recheck: ' + str(root))
        if not (marker.get('ticket_binding') or (marker['released'] and (
                marker.get('tickets') or marker.get('released_for_tickets')
                or marker.get('release_origin') == 'ticket'))):
            continue
        if within(root, item) and copied_fixture_marker(staged_item, physical, marker):
            continue
        if not legacy_owner_release(marker) and marker.get('workspace_identity') != workspace_identity(physical):
            raise ValueError('ticket workspace directory identity unresolved; retained: ' + str(root))
        binding = json.dumps(marker.get('ticket_binding'), sort_keys=True)
        if binding not in checked:
            checked[binding] = ticket_release_reason(marker, read_status)
        if reason := checked[binding]:
            raise ValueError(f'{reason}; retained: {root}')
    return bool(checked)


def validate_move(decision, path, installations, shared, observed_shared, round_hold, keep,
                  session_id, include_released, modes):
    """Finish the filesystem and policy checks before the final process read."""
    item = Path(decision['path'])
    before = decision['inventory']
    inventory_unchanged = inventory_stamps_match(before)
    shared_unchanged = observed_shared == shared and inventory_stamps_match(shared)
    validate_workspace_scope(decision, item, keep, session_id, include_released)
    if not inventory_unchanged:
        raise ValueError('item changed during inspection/Trash moves; stopped')
    if round_hold:
        raise ValueError(str(round_hold) + '; stopped before Trash')
    if not shared_unchanged:
        raise ValueError('shared round contents changed during inspection; stopped')
    root = permission_root(item, decision['kind'], session_id)
    writable_directory(path.parent, before.get(path.parent) or shared.get(os.fspath(path.parent)), root, modes)
    if stat.S_ISDIR(before[path][2]):
        writable_directory(path, before[path], root, modes)
    expected = before[path]
    observed = path_stamp(path)
    if path in modes:
        # Our own chmod may change only mode and ctime.
        valid = observed is not None and observed[:5] == (*expected[:2], expected[2] | stat.S_IWUSR, *expected[3:5])
    else:
        valid = observed == expected
    if not valid:
        raise ValueError('item changed during inspection/Trash moves; stopped')

    # Permission preparation and its stat checks also precede the last policy
    # check and process observation.
    validate_workspace_scope(decision, item, keep, session_id, include_released)
    if any(path_stamp(file, follow_symlinks=follow) != stamp for (file, follow), stamp in installations.items()):
        raise ValueError('installed round changed; rerun preview with its qualified copy retained')


def staged_path(path, source, staged):
    return staged / path.relative_to(source) if within(path, source) else path


def validate_staged(decision, source, staged, modes, keep, session_id, include_released):
    """Validate the complete checkout under its new name against the plan."""
    def relocate(path):
        return staged_path(path, source, staged)

    item = relocate(Path(decision['path']))
    validate_workspace_scope(decision, item, keep, session_id, include_released, source=source, staged=staged)
    actual = inventory(item)
    expected = decision['inventory']
    if len(actual) != len(expected):
        raise ValueError('item changed during inspection/Trash moves; stopped')
    for path, stamp in expected.items():
        observed = actual.get(relocate(path))
        if path in modes:
            stamp = (*stamp[:2], stamp[2] | stat.S_IWUSR, *stamp[3:])
        # Staging changes source ctime and the direct parent's directory stamp.
        # The full walk still has to find exactly the same children in both.
        length = 5 if path == source else 3 if path == source.parent else len(stamp)
        if (observed is None or observed[:length] != stamp[:length]
                or (path == source and observed[6:] != stamp[6:])):
            raise ValueError('item changed during inspection/Trash moves; stopped')
    if reason := workspace_protection(item, actual, scratch=True):
        raise ValueError(reason)
    return actual


def confirm_staged_round(parent, workspaces, shared, contents, fingerprint, previous):
    if workspaces is None:
        return
    # The expected snapshots are comparisons, not current receipt evidence.
    observed, read_contents = {}, {}
    hold = shared_round_holds({parent: workspaces}, fingerprint, previous, observed, read_contents).get(parent)
    if hold or read_contents.get(parent, {}) != contents or observed.get(parent, {}) != shared:
        raise ValueError('shared round contents changed during inspection; stopped')


def staged_counterpart(item, actual, installed_info, installations, fingerprint, previous, kind,
                       retained_repo, relocation):
    if installation_observation(installed_info) != (fingerprint, previous, installations):
        raise ValueError('installed round changed; rerun preview with its qualified copy retained')
    marker = read_marker(item) if stat.S_ISDIR(actual[item][2]) else None
    copies, stage_hold = worker_lane_provenance(item, actual, kind, marker, retained_repo, relocation)
    return marker, copies, stage_hold


def check_staged_receipts(item, actual, fingerprint, previous, kind, relocation, counterpart):
    marker, copies, stage_hold = counterpart
    receipts = checkout_receipts(item, actual, marker, copies, relocation)
    if relocation and independent_stage_debug_tree(item, actual, kind, marker, relocation) is not None:
        lane = item / 'src/.local/build'
        receipts = (path for path in receipts if not within(path, lane))
        stage_hold = None
    if reason := build_identity_hold(receipts, fingerprint, previous) or stage_hold:
        raise ValueError(reason + '; stopped before Trash')


def check_staged_policy(actual, installed_info, installations, fingerprint, previous, kind,
                        retained_repo=None, relocation=None):
    item = next(iter(actual))
    counterpart = staged_counterpart(item, actual, installed_info, installations, fingerprint, previous, kind,
                                     retained_repo, relocation)
    check_staged_receipts(item, actual, fingerprint, previous, kind, relocation, counterpart)


def validate_staged_file(decision, path, staged):
    if path in decision['move_file_hashes'] and blob_id(staged) != decision['move_file_hashes'][path]:
        raise ValueError('item changed during inspection/Trash moves; stopped')


def restore_staged(trash, path, staged):
    try:
        trash.rename_exclusive(staged, path)
        return None
    except FileExistsError:
        return 'original name occupied; staged content retained at ' + str(staged)
    except OSError as error:
        return 'could not restore staged content at ' + str(staged) + ': ' + str(error)


def record_move(decision, path, destination, timings, unsynced=False):
    receipt = {'source': str(path), 'trash': str(destination), 'bytes': decision['move_bytes'][path],
               'reason': decision['reason'], **timings}
    if nonce := decision.get('journal_nonces', {}).get(path):
        receipt.update(stage_nonce=nonce, journal_state='pending')
    if unsynced:
        receipt['durability'] = 'unsynced'
    decision['public']['destinations'].append(receipt)
    decision['public']['moved_count'] += 1
    decision['public']['moved_bytes'] += receipt['bytes']
    print(json.dumps({'action': 'trash_move', **receipt}), flush=True)


def note_directory_changes(expected, shared, directories):
    """Account for our own rename without adopting unplanned checkout entries."""
    for directory in directories:
        key = os.fspath(directory)
        if directory not in expected and key not in shared:
            continue
        current = path_stamp(directory)
        if directory in expected:
            names = {path.name for path in expected if path.parent == directory}
            if set(os.listdir(directory)) != names or path_stamp(directory) != current:
                raise ValueError('remaining files changed during Trash move; stopped')
        for observations, entry in ((expected, directory), (shared, key)):
            if entry not in observations:
                continue
            if current is None or current[:3] != observations[entry][:3]:
                raise ValueError('remaining directory changed during Trash move: ' + str(directory))
            observations[entry] = current[:len(observations[entry])]


def apply_batch(batch, installations, fingerprint, process_reader, mover,
                session_id, include_released, *, installed_info, previous, rounds, shared_snapshots,
                shared_contents, keep, trash, deadline=None):
    batch = [(d, p) for d, p in batch if not d.get('stopped')]
    if not batch:
        return
    decisions = list({id(d): d for d, _ in batch}.values())
    prepared = {}
    if mover is None:
        for decision, path in batch:
            try:
                prepared[path] = trash.prepare(path, decision['inventory'][path])
            except (OSError, ValueError) as error:
                move_error(decision, error, path)
    stage_batch = [(decision, path) for decision, path in batch if mover is not None or path in prepared]
    try:
        allocated = {path: decision['move_allocated_bytes'][path] for decision, path in stage_batch
                     if path in prepared}
        run_id = os.environ.get(APPLY_RUN_ID)
        if run_id and not re.fullmatch(r'[0-9a-f]{32}', run_id):
            raise ValueError('invalid scratch apply run ID')
        logical = {path: decision['move_bytes'][path] for decision, path in stage_batch} if run_id else None
        intents = trash.prepare_stages(((path, decision['inventory'][path]) for decision, path in stage_batch),
                                       prepared, allocated, run_id=run_id or None, logical=logical)
        journal = stage_records_path()
        prepared_journal = path_stamp(journal)
        if stage_batch and prepared_journal is None:
            raise ValueError('prepared scratch stage journal disappeared')
    except (OSError, ValueError) as error:
        for decision, path in stage_batch:
            move_error(decision, error, path, stop=True)
        return
    first = True
    completed = []
    moved = {}
    retry = []
    for offset, (decision, path) in enumerate(batch):
        if apply_timed_out(deadline):
            break
        if decision.get('stopped') or (mover is None and path not in prepared):
            continue
        item = Path(decision['path'])
        parent = item.parent
        shared = shared_snapshots.get(parent, {})
        contents = shared_contents.get(parent, {})
        observed, read_contents = {}, {}
        try:
            # The first path can stop early on a known process hold before
            # scanning receipts or inventory. In a split round, also observe
            # after the shared scan so a hold can avoid the inventory pass.
            preflight, first = first, False
            early_processes = list(process_reader()) if preflight else []
            if used_items(early_processes, (item,)):
                raise ValueError('running process began using item; stopped')
            # A fresh walk rediscovers receipts even when an earlier rename
            # updated the same directory's timestamp.
            round_roots = {parent: rounds[parent]} if parent in rounds else {}
            hold = shared_round_holds(round_roots, fingerprint, previous, observed, read_contents).get(parent)
            if preflight and round_roots and used_items(process_reader(), (item,)):
                raise ValueError('running process began using item; stopped')
            if not hold and read_contents.get(parent, {}) != contents:
                raise ValueError('shared round contents changed during inspection; stopped')
        except (OSError, ValueError, subprocess.SubprocessError) as error:
            move_error(decision, error, path, stop=True)
            continue
        modes = {}
        destination = None
        staged = None
        try:
            try:
                if stop_for_recovery(decision, path, sibling_recovery(path)):
                    continue
                validate_move(decision, path, installations, shared, observed.get(parent, {}), hold, keep,
                              session_id, include_released, modes)
            except PermissionError as error:
                move_error(decision, error, path)
                continue
            except (OSError, ValueError) as error:
                move_error(decision, error, path, stop=True)
                continue
            try:
                if apply_timed_out(deadline):
                    raise ValueError('scratch apply reached its time limit; stopped')
                if used_items(processes_before_move(process_reader, modes), (item,)):
                    raise ValueError('running process began using item; stopped')
            except (OSError, ValueError, subprocess.SubprocessError) as error:
                move_error(decision, error, path, stop=True)
                continue
            staged = trash.stage(path)
            try:
                workspaces = rounds.get(parent)
                staged_shared = shared
                if workspaces is not None and path == item:
                    original = os.fspath(item)
                    workspaces = workspaces | {original: None, os.fspath(staged): workspaces[original]}
                    if parent in modes:
                        key = os.fspath(parent)
                        device, inode, mode = shared[key]
                        staged_shared = shared | {key: (device, inode, mode | stat.S_IWUSR)}
                actual = validate_staged(decision, path, staged, modes, keep, session_id, include_released)
                confirm_staged_round(parent, workspaces, staged_shared, contents, fingerprint, previous)
                if used_items(processes_before_move(process_reader, modes), (item, staged)):
                    raise ValueError('running process began using item; stopped')
                check_staged_policy(actual, installed_info, installations, fingerprint, previous, decision['kind'],
                                    decision.get('retained_repo'), (path, staged))
                if reason := git_work_hold(actual):
                    raise ValueError(reason + '; stopped before Trash')

                validate_staged_file(decision, path, staged)
                if path_stamp(path) is not None:
                    raise ValueError('original name reappeared before Trash')
                staged_item = staged if path == item else item
                status_checked = recheck_move_tickets(decision, path, staged, decision.get('ticket_status_reader'))
                validate_workspace_scope(decision, staged_item, keep, session_id, include_released,
                                         source=path, staged=staged)
                if status_checked and (reason := workspace_protection(staged_item, actual, scratch=True)):
                    raise ValueError(reason)
                if not inventory_stamps_match(actual):
                    raise ValueError('item changed during inspection/Trash moves; stopped')
                if apply_timed_out(deadline):
                    raise ValueError('scratch apply reached its time limit; stopped')
                if status_checked and used_items(processes_before_move(process_reader, modes), (item, staged)):
                    raise ValueError('running process began using item; stopped')

                gate_started = time.monotonic_ns()
                # Re-observe the move's authority in order. The plan is only
                # the comparison target for observations made inside this gate.
                recheck_move_tickets(decision, path, staged, decision.get('ticket_status_reader'))
                current = inventory(staged_item)
                counterpart = staged_counterpart(staged_item, current, installed_info, installations,
                                                 fingerprint, previous, decision['kind'],
                                                 decision.get('retained_repo'), (path, staged))
                confirm_staged_round(parent, workspaces, staged_shared, contents, fingerprint, previous)
                check_staged_receipts(staged_item, current, fingerprint, previous, decision['kind'],
                                      (path, staged), counterpart)
                validate_workspace_scope(decision, staged_item, keep, session_id, include_released,
                                         source=path, staged=staged)
                if reason := workspace_protection(staged_item, current, scratch=True):
                    raise ValueError(reason)
                recovery = sibling_recovery(path, staged) or late_tree_recovery(staged_item, actual, staged)
                if stop_for_recovery(decision, path, recovery):
                    continue
                if path_stamp(journal) != prepared_journal:
                    raise ValueError('scratch stage journal changed during inspection; stopped')
                if path_stamp(path) is not None:
                    raise ValueError('original name reappeared before Trash')
                if inventory(staged_item, require_stable_directories=True) != actual:
                    raise ValueError('item changed during inspection/Trash moves; stopped')
                if apply_timed_out(deadline):
                    raise ValueError('scratch apply reached its time limit; stopped')
                process_started = time.monotonic_ns()
                if used_items(processes_before_move(process_reader, modes), (item, staged)):
                    raise ValueError('running process began using item; stopped')
                if apply_timed_out(deadline):
                    raise ValueError('scratch apply reached its time limit; stopped')
            except (OSError, ValueError, subprocess.SubprocessError) as error:
                move_error(decision, error, path, stop=True)
                continue
            if mover is None:
                trash.rename_exclusive(staged, prepared[path])
                rename_returned = time.monotonic_ns()
                destination = prepared[path]
            else:
                # Test adapters get both the receipt source and its physical name.
                receipts = iter(mover([path], staged=staged))
                receipt = next(receipts, None)
                rename_returned = time.monotonic_ns()
                if receipt is None:
                    raise ValueError('Trash receipts incomplete; inspect paths before retry')
                source, reported_destination = receipt
                if source != path:
                    raise ValueError('unexpected or duplicate Trash receipt; stopped')
                destination = reported_destination
            timings = {'final_gate_ms': (rename_returned - gate_started) / 1_000_000,
                       'residual_window_ms': (rename_returned - process_started) / 1_000_000}
            if mover is None:
                nonce = stage_nonce(staged)
                decision.setdefault('journal_nonces', {})[path] = nonce
                if run_id:
                    print(json.dumps({'action': 'rename_receipt', 'nonce': nonce, 'source': str(path),
                                      'trash': str(destination), 'bytes': decision['move_bytes'][path],
                                      'reason': decision['reason'], **timings}), flush=True)
        except (OSError, subprocess.SubprocessError) as error:
            move_error(decision, error, path)
            retry = batch[offset + 1:]
        except ValueError as error:
            move_error(decision, error, path, stop=True)
        finally:
            try:
                restore_path = destination
                if staged is not None and destination is None:
                    if error := restore_staged(trash, path, staged):
                        decision['public']['staged_path'] = str(staged)
                        move_error(decision, decision['public']['reason'] + '; ' + error, path, stop=True)
                        restore_path = staged
                        if 'recovery_path' not in decision['public'] and (stamp := path_stamp(staged)):
                            decision['public'].update(recovery_details(staged, stamp, stage_index()))
                    else:
                        relocate_recovery(decision['public'], staged, path)
                        completed.extend(stage_completions(decision, path, staged, path, 'restored', intents))
                restore_modes(modes)
                changed_dirs = set(modes)
                expected = decision['inventory']
                if staged is not None:
                    changed_dirs.add(path.parent)
                    if destination is None and restore_path is None and not decision.get('stopped'):
                        current = path_stamp(path)
                        # A rolled-back backend failure changes the root's ctime.
                        if current is None or current[:5] != expected[path][:5]:
                            raise ValueError('staged source changed during Trash move; stopped')
                        expected[path] = current
                if destination is not None:
                    moved[id(decision)] = decision
                    changed_dirs.discard(path)
                if destination is not None:
                    if path == item:
                        expected.clear()
                        # The prior workspace no longer owns this name. If it
                        # reappears, scan it as part of the round's shared tree.
                        if parent in rounds:
                            rounds[parent].pop(os.fspath(item))
                    else:
                        prefix = os.fspath(path) + '/'
                        for entry in [entry for entry in expected if entry == path or os.fspath(entry).startswith(prefix)]:
                            del expected[entry]
                note_directory_changes(expected, shared, changed_dirs)
            except (OSError, ValueError) as error:
                move_error(decision, error, path, stop=True)
        if destination is not None:
            unsynced = False
            try:
                unsynced = mover is None and not sync_trash_move(destination)
                completed.extend(stage_completions(decision, path, staged, destination, 'finished', intents,
                                                   rename_confirmed=mover is None))
            except OSError as error:
                move_error(decision, error, path, stop=True)
                unsynced = True
            record_move(decision, path, destination, timings, unsynced)
            if mover is not None:
                try:
                    if next(receipts, None) is not None:
                        raise ValueError('unexpected or duplicate Trash receipt; stopped')
                except (OSError, subprocess.SubprocessError) as error:
                    move_error(decision, ValueError('Trash backend failed after confirmed moves: ' + str(error)), path)
                except ValueError as error:
                    move_error(decision, error, path, stop=True)
        if retry:
            break

    try:
        if path_stamp(journal) != prepared_journal:
            raise ValueError('scratch stage journal changed during inspection')
        settled = finish_stage_batch(stage_batch, trash, completed, intents)
    except (OSError, ValueError) as error:
        for decision in decisions:
            move_error(decision, ValueError('could not finish scratch stage journal: ' + str(error)), stop=True)
        return

    # The immediate receipt is pending until the journal has durably settled.
    for decision in moved.values():
        for receipt in decision['public']['destinations']:
            if receipt.get('stage_nonce') in settled:
                receipt['journal_state'] = 'settled'

    # Receipt reporting and post-move inventories stay outside the rename gate.
    for decision in moved.values():
        if decision.get('stopped'):
            continue
        item = Path(decision['path'])
        try:
            actual = inventory(item) if decision['inventory'] or path_stamp(item) is not None else {}
            if actual != decision['inventory']:
                raise ValueError('remaining files changed during Trash move; stopped')
        except (OSError, ValueError) as error:
            move_error(decision, error, stop=True)
    if retry and not apply_timed_out(deadline):
        apply_batch(retry, installations, fingerprint, process_reader, mover, session_id, include_released,
                    installed_info=installed_info, previous=previous, rounds=rounds,
                    shared_snapshots=shared_snapshots, shared_contents=shared_contents, keep=keep, trash=trash,
                    deadline=deadline)


def clean(sessions, qualification, repo, installed_info, keep=(), apply=False,
          process_reader=None, mover=None, clock=time.time,
          session_id=None, include_released=False, after_inspection=None, preview_pool=None,
          owned_qualification=False, deadline=None, install_authority=None, ticket_status_reader=None):
    if not session_id:
        raise ValueError('caller session unknown; supply --session-id for your own session')
    inherited = publication.inherited_fd() if apply and owned_qualification else None
    lease = (publication_lock('scratch apply', timeout=SCRATCH_WAIT_SECONDS, inherited=inherited)
             if apply else nullcontext())
    with lease:
        try:
            return clean_candidates(sessions, qualification, repo, installed_info, keep, apply,
                                    process_reader or running_paths, mover, clock, session_id, include_released,
                                after_inspection, preview_pool, owned_qualification, deadline, install_authority,
                                ticket_status_reader)
        except StageJournalUnavailable as error:
            print(json.dumps({'action': 'kept_error', 'reason': str(error)}), flush=True)
            return 1


def clean_candidates(sessions, qualification, repo, installed_info, keep, apply, process_reader,
                     mover, clock, session_id, include_released, after_inspection, preview_pool,
                     owned_qualification, deadline, install_authority, ticket_status_reader):
    failed = False
    records = stage_index()
    items = list(candidates(sessions, qualification, session_id, include_released, records=records,
                            owned_qualification=owned_qualification))
    rounds = shared_rounds(items)
    if owned_qualification:
        install_authority = install_authority or {}
        items = [(item, kind) for item, kind in items if str(item) in install_authority]
    objects = git_objects(repo) if items else set()
    fingerprint, previous, installations = installation_observation(installed_info) if items else (None, None, {})
    processes = process_reader() if items else []
    used = used_items(processes, (item for item, _ in items))
    shared_snapshots, shared_contents = ({}, {}) if apply else (None, None)
    round_holds = shared_round_holds(rounds, fingerprint, previous, shared_snapshots, shared_contents)
    if not apply:
        # Background du starts after process inspection so its own path arguments
        # are never observed as a process using an item.
        sizer = after_inspection() if after_inspection else None
        return 1 if preview_items(items, objects, used, fingerprint, keep, clock, session_id,
                                  include_released, executor=preview_pool, sizer=sizer,
                                  previous=previous, round_holds=round_holds, records=records,
                                  mark_args=(sessions, qualification, repo), retained_repo=repo) or failed else 0
    trash = None
    for offset in range(0, len(items), ITEM_BATCH_SIZE):
        if apply_timed_out(deadline):
            return APPLY_TIMED_OUT
        # A previous batch can leave a new unresolved stage after a failed
        # restore. The next plan must see it even if its name was changed.
        if offset:
            records = stage_index()
        pending = []
        for item, kind in items[offset:offset + ITEM_BATCH_SIZE]:
            if apply_timed_out(deadline):
                break
            try:
                # An old --preview is never an executable deletion plan.
                if not in_scope(item, kind, session_id, include_released):
                    raise ValueError('workspace ownership/release changed; retained')
                if owned_qualification:
                    check_install_release(item, session_id, install_authority[str(item)])
                marker_roots = item.parents if item.is_symlink() or not item.is_dir() else (item, *item.parents)
                markers = {marker: path_stamp(marker)
                           for marker in map(workspace_marker_path, marker_roots)}
                decision = plan(item, kind, objects, [item] if item in used else [], fingerprint, keep, clock(),
                                previous=previous, round_hold=round_holds.get(item.parent), records=records,
                                measure_blocks=mover is None, retained_repo=repo,
                                install_authority=install_authority if owned_qualification else None)
                public = preview_public(decision)
                carried, settled = planned_stage_outcomes(decision, records)
                if settled:
                    append_stage_journal(settled[nonce] for nonce in sorted(settled))
                if decision['moves']:
                    if owned_qualification:
                        decision['install_authority'] = install_authority
                    decision['ticket_status_reader'] = ticket_status_reader
                    decision['carried_stages'] = carried
                    public.update(action='trashed', destinations=[], moved_count=0, moved_bytes=0)
                    decision['public'] = public
                    decision['retained_repo'] = repo
                    decision['markers'] = markers
                    # A rename replaces the selected entry's ctime. Preserve
                    # proof of the bytes when the selected entry is a file.
                    decision['move_file_hashes'] = {
                        path: blob_id(path) for path in decision['moves']
                        if stat.S_ISREG(decision['inventory'][path][2])
                    }
                    # Use planned metadata for nested marker identity as well.
                    for path, stamp in decision['inventory'].items():
                        if path.name.casefold() == WORKSPACE_MARKER:
                            markers.setdefault(path, stamp)
                    pending.append(decision)
                else:
                    print(json.dumps(public, sort_keys=True))
            except (OSError, ValueError, subprocess.SubprocessError) as error:
                print(json.dumps({'path': str(item), 'action': 'kept_error', 'reason': str(error)}))
                failed = True
        if pending and after_inspection:
            after_inspection()  # Optional synchronous sizing, before the pre-move observations.
            after_inspection = None
        for batch in move_batches((d, p) for d in pending for p in d['moves']):
            if apply_timed_out(deadline):
                break
            try:
                if trash is None:
                    trash = ScratchTrash()
                apply_batch(batch, installations, fingerprint, process_reader, mover, session_id, include_released,
                            installed_info=installed_info, previous=previous, rounds=rounds,
                            shared_snapshots=shared_snapshots, shared_contents=shared_contents, keep=keep, trash=trash,
                            deadline=deadline)
            except (OSError, ValueError, subprocess.SubprocessError) as error:
                for decision in {id(d): d for d, _ in batch}.values():
                    move_error(decision, error, stop=True)
        for decision in pending:
            if (apply_timed_out(deadline) and not decision['public']['moved_count']
                    and not decision['public'].get('errors')):
                decision['public'].update(action='kept', reason='scratch apply reached its time limit')
            failed |= decision['public']['action'] == 'kept_error'
            print(json.dumps(decision['public'], sort_keys=True))
    return APPLY_TIMED_OUT if apply_timed_out(deadline) else int(failed)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument('--mark', type=Path, help='protect a persistent workspace owned by this session')
    mode.add_argument('--worker-debug-path', type=Path,
                      help='read-only preflight for a managed worker SwiftPM build or test')
    mode.add_argument('--release', type=Path, help='release your marked workspace for later cleanup')
    mode.add_argument('--release-ticket', action='append', metavar='KEY',
                      help='release every marked folder of yours whose tickets are all named here (repeatable)')
    mode.add_argument('--release-done', action='store_true',
                      help='release every marked folder of yours whose tickets are all Done or canceled (read-only status check)')
    mode.add_argument('--preview', action='store_true')
    mode.add_argument('--apply', action='store_true', help='move eligible paths to macOS Trash; never permanently delete')
    parser.add_argument('--purpose', help='workspace purpose; required with --mark')
    parser.add_argument('--ticket', action='append', metavar='KEY',
                        help='with --mark: owning ticket key (repeatable; or CHECKLIST_TICKETS=CL-1,CL-2); required for a new mark')
    parser.add_argument('--cli', type=Path, default=Path('/Applications/Checklist.app/Contents/MacOS/checklist'),
                        help='with --release-done or --apply: Checklist CLI used for read-only ticket status')
    parser.add_argument('--project-id', help='project UUID for a bound mark or release status scope (default: resolve --repo)')
    parser.add_argument('--ticket-id', action='append', metavar='KEY=UUID',
                        help='with --mark: bind each registered key to its immutable ticket ID')
    parser.add_argument('--budget-gb', type=float,
                        default=float(os.environ.get('CHECKLIST_CLEANUP_BUDGET_GB', DEFAULT_BUDGET_GB)),
                        help='allocated-byte budget for scratch, evidence, build and qualification folders')
    parser.add_argument('--stage', action='store_true', help='with --mark: reserve this workspace for release staging')
    parser.add_argument('--allow-over-budget', action='store_true', help='with --mark: permit a new mark over budget')
    parser.add_argument('--reason', help='with --allow-over-budget: record why the new workspace is needed')
    parser.add_argument('--installing-session', type=float, metavar='SECONDS', help=argparse.SUPPRESS)
    parser.add_argument('--source-fingerprint', type=validate_fingerprint,
                        help='with --mark: bind a disposable qualification run to its exact build source fingerprint')
    parser.add_argument('--session-id', default=native_session(),
                        help='caller session (default: CODEX_THREAD_ID, CLAUDE_CODE_SESSION_ID, CLAUDE_SESSION_ID or CHECKLIST_SESSION_ID); never name another session')
    parser.add_argument('--include-released', action='store_true',
                        help='also inspect foreign roots explicitly released by their owning session')
    parser.add_argument('--sessions-root', type=Path, default=Path(f'/private/tmp/claude-{os.getuid()}'))
    parser.add_argument('--qualification-root', type=Path, default=Path.home() / 'Library/Caches/ChecklistQualification')
    parser.add_argument('--repo', type=Path, default=REPO, help='retained Checklist repository holding recoverable bytes')
    parser.add_argument('--installed-info', type=Path, default=Path('/Applications/Checklist.app/Contents/Resources/build-info.json'))
    parser.add_argument('--keep-qualified', type=Path, action='append', default=[],
                        help='also retain this exact qualified round or assigned persistent slot (repeatable)')
    args = parser.parse_args()
    if not math.isfinite(args.budget_gb) or args.budget_gb < 0:
        parser.error('--budget-gb must be finite and nonnegative')
    installing = args.installing_session is not None
    if installing and (not args.apply or args.include_released
                       or not math.isfinite(args.installing_session) or args.installing_session <= 0):
        parser.error('--installing-session requires a positive time limit and --apply in the caller session')
    if (args.stage or args.allow_over_budget or args.reason is not None) and args.mark is None:
        parser.error('--stage, --allow-over-budget and --reason are only valid with --mark')
    if args.allow_over_budget != bool(args.reason and args.reason.strip()) or (args.reason is not None and not args.allow_over_budget):
        parser.error('--allow-over-budget and a nonblank --reason must be given together')
    host_session = native_session()
    if host_session and args.session_id != host_session:
        parser.error('--session-id cannot override the host caller; use --include-released for released foreign roots')
    if not args.session_id or args.session_id in {'.', '..'} or '/' in args.session_id or not args.session_id.strip():
        parser.error('caller session unknown/invalid; --session-id must name your own session')
    if args.source_fingerprint is not None and args.mark is None:
        parser.error('--source-fingerprint is only valid with --mark')
    if args.purpose is not None and args.mark is None:
        parser.error('--purpose is only valid with --mark')
    if args.ticket is not None and args.mark is None and not os.environ.get(TICKETS_ENVIRONMENT):
        parser.error('--ticket is only valid with --mark')
    if args.ticket is not None and any(not TICKET.fullmatch(key) for key in args.ticket):
        parser.error('--ticket must be a ticket key such as CL-10')
    if args.mark is not None and not args.ticket and os.environ.get(TICKETS_ENVIRONMENT, '').strip():
        args.ticket = requested_tickets()
    registered = None
    if args.mark is not None and not args.ticket:
        try:
            registered = (read_marker(args.mark.expanduser()) or {}).get('tickets')
        except (OSError, ValueError):
            registered = None
        if not registered:
            parser.error('--mark requires --ticket KEY (repeatable): register every new work folder with its tickets')
    binding = None
    if args.ticket_id is not None:
        if args.mark is None or args.project_id is None:
            parser.error('--ticket-id requires --mark and --project-id')
        try:
            bindings = dict(value.split('=', 1) for value in args.ticket_id)
            if len(bindings) != len(args.ticket_id):
                raise ValueError('duplicate --ticket-id key')
            binding = validate_ticket_binding({'project_id': args.project_id, 'tickets': bindings},
                                              args.ticket or registered)
        except ValueError as error:
            parser.error('invalid --ticket-id KEY=UUID: ' + str(error))
    sessions = args.sessions_root.expanduser()
    qualification = args.qualification_root.expanduser()
    for root in (sessions, qualification):
        if root.is_symlink():
            parser.error('scratch roots must not be symbolic links: ' + str(root))
    sessions, qualification, repo = sessions.resolve(), qualification.resolve(), args.repo.expanduser().resolve()
    keep = [path.expanduser().resolve() for path in args.keep_qualified]
    if args.release_ticket is not None or args.release_done:
        if args.release_ticket is not None:
            if any(not TICKET.fullmatch(key) for key in args.release_ticket):
                parser.error('--release-ticket must be a ticket key such as CL-10')
            named = set(args.release_ticket)
            reader = lambda keys: {key: 'done' for key in keys if key in named}
        else:
            reader = cli_status_reader(args.cli.expanduser(), repo, args.project_id, identity=True)
        status = release_finished(ticket_roots(sessions, qualification, args.session_id), args.session_id, reader,
                                  installing=args.release_done)
        if args.release_done:
            report_unmarked(sessions, qualification, repo, args.session_id)
        return status
    if args.mark is not None or args.release is not None:
        root = (args.mark if args.mark is not None else args.release).expanduser()
        if args.mark and not (root.is_symlink() or not root.is_dir()) and not args.allow_over_budget:
            if read_marker(root) is None:
                refusal = check_mark_budget(sessions, qualification, repo, args.installed_info.expanduser(),
                                            args.session_id, args.budget_gb * 1e9, keep)
                if refusal is not None:
                    print(json.dumps({'path': str(root.resolve()), **refusal}), flush=True)
                    return 1
        lease = publication_lock('qualification marker') if args.source_fingerprint is not None else nullcontext()
        with lease:
            value = write_marker(root, args.session_id, args.purpose, args.release is not None,
                                 source_fingerprint=args.source_fingerprint, tickets=args.ticket,
                                 stage=args.stage if args.mark else None, over_budget_reason=args.reason,
                                 ticket_binding=binding)
        resolved = root.resolve()
        debug = {}
        if args.mark and args.source_fingerprint is None and any(p.name == 'scratchpad' for p in resolved.parents):
            debug = debug_tree_policy(resolved)
        print(json.dumps({'path': str(resolved), 'action': 'released' if args.release else 'marked',
                          **value, **debug}))
        # A layout conflict prevents successful registration for build reuse,
        # but the newly published marker still protects the existing data.
        return int('debug_tree_issue' in debug)
    if args.worker_debug_path is not None:
        print(worker_debug_path(args.worker_debug_path.expanduser(), sessions, args.session_id))
        return 0
    groups = storage_groups(sessions, qualification, repo)
    # Preview sizes the folders in background du calls while it inspects items
    # (CL-359 speed), started after process inspection; apply sizes them after its moves.
    sizers = []
    def start_sizes():
        # Candidate boundaries also partition nested held workspaces. du never
        # walks their parent and then walks each held child again.
        targets = [item for item, _ in candidates(sessions, qualification, args.session_id, args.include_released)]
        sizers.append(background_sizes(groups, targets=targets, target_split=2))
        return sizers[-1]
    try:
        install_options = {}
        if args.apply:
            install_options['ticket_status_reader'] = cli_status_reader(
                args.cli.expanduser(), repo, args.project_id or os.environ.get('CHECKLIST_PROJECT_ID'),
                timeout=10, identity=True)
        if installing:
            authority = json.load(sys.stdin)
            if not isinstance(authority, dict):
                raise ValueError('install apply requires a verified workspace release map')
            install_options['install_authority'] = authority
        result = clean(sessions, qualification, repo,
                       args.installed_info.expanduser(), keep,
                       args.apply, session_id=args.session_id, include_released=args.include_released,
                       after_inspection=None if args.apply else start_sizes,
                       preview_pool=None if args.apply else preview_executor,
                       owned_qualification=installing,
                       deadline=time.monotonic() + args.installing_session if installing else None, **install_options)
    except PublicationBusy as error:
        print(json.dumps({'action': 'kept_error', 'reason': str(error)}), flush=True)
        return 1
    if args.preview:
        report_unmarked(sessions, qualification, repo, args.session_id, containers_only=True)
    if not installing:
        storage_report(groups, args.budget_gb * 1e9, sizers[0] if sizers else None)
    return result


if __name__ == '__main__':
    try:
        sys.exit(main())
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        print('Scratch cleanup refused: ' + str(error), file=sys.stderr)
        sys.exit(1)
