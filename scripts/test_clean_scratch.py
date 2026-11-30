"""Scratch cleanup tests use temporary fixtures only; never real scratch or Trash."""
import ast
import errno
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, contextmanager, redirect_stdout
from datetime import datetime, timezone
import io
import json
import os
from pathlib import Path
import plistlib
import select
import shutil
import subprocess
import stat
import sys
import tempfile
from threading import Event
import time
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'script'))
import clean_scratch as cleanup
import publication_lock as publication
from retire_old_bundles import trash


def capture_pair(test, worker, capture_source=b'immutable checkout source', *, stage=False):
    """Write both sides of the captured source layout with a real manifest digest."""
    inventory_helper = Path(cleanup.__file__).with_name('build_input_inventory.py')
    agents = ('org.checklist.service.plist', 'org.checklist.coordination.plist')
    files = {
        'VERSION': b'0.0.1\n',
        'Package.swift': test.package,
        'Package.resolved': b'{}\n',
        'Sources/File.swift': capture_source,
        'Resources/AppIcon.icns': b'fixture icon',
        'script/build_input_inventory.py': inventory_helper.read_bytes(),
    }
    for agent in agents:
        files['Resources/' + agent] = (inventory_helper.parent.parent / 'Resources' / agent).read_bytes()
    for folder in ('skills', 'plugins', 'templates'):
        files[folder + '/fixture/payload.txt'] = folder.encode()
    inputs = [{'path': path, 'sha256': cleanup.hashlib.sha256(payload).hexdigest(),
               'size': len(payload), 'executable': False} for path, payload in sorted(files.items())]
    manifest = {'inputs': inputs, 'configuration': 'release',
                'toolchain': 'fixture', 'build_scope': 'install'}
    canonical = json.dumps(manifest, sort_keys=True, separators=(',', ':')).encode()
    fingerprint = cleanup.hashlib.sha256(canonical).hexdigest()
    manifest.update(schema_version=1, source_root=str(test.repo), source_fingerprint=fingerprint,
                    build_id=fingerprint[:16], build_number=10, production_version='0.0.1',
                    version='0.0.1.1', signing_profile='ad-hoc', signing_identity_sha256='e' * 64,
                    installable=True)
    lane = Path('.local/build') / fingerprint
    original, local = test.repo / lane, worker / 'src' / lane
    for capture in (original, local):
        test.write(capture, 'capture-manifest.json', json.dumps(manifest).encode())
        for path, payload in files.items():
            test.write(capture, 'source/' + path, payload)
        if not stage:
            continue
        names = ('ChecklistApp', 'ChecklistService', 'checklist')
        resources = 'Checklist.app/Contents/Resources/'
        test.write(capture, resources + 'build-info.json', json.dumps(manifest).encode())
        test.write(capture, resources + 'source-manifest.json', json.dumps(manifest).encode())
        test.write(capture, resources + 'AppIcon.icns', files['Resources/AppIcon.icns'])
        for agent in agents:
            test.write(capture, 'Checklist.app/Contents/Library/LaunchAgents/' + agent,
                       files['Resources/' + agent])
        for path, content in files.items():
            if path.split('/', 1)[0] in {'skills', 'plugins', 'templates'}:
                test.write(capture, resources + path, content)
        plist = {'CFBundleIdentifier': 'org.checklist.app', 'CFBundleExecutable': 'ChecklistApp',
                 'CFBundleIconFile': 'AppIcon', 'CFBundleShortVersionString': '0.0.1',
                 'CFBundleVersion': '10', 'ChecklistVersion': '0.0.1.1',
                 'ChecklistBuildID': manifest['build_id']}
        test.write(capture, 'Checklist.app/Contents/Info.plist', plistlib.dumps(plist))
        for name in names:
            test.write(capture, 'Checklist.app/Contents/MacOS/' + name, name.encode()).chmod(0o755)
        write_stage_receipt(test, capture, manifest)
    return fingerprint, original, local


def write_stage_receipt(test, capture, manifest, *, bundle=None):
    binaries = (bundle if bundle is not None else capture / 'Checklist.app') / 'Contents/MacOS'
    receipt = {'schema_version': 1, 'build_id': manifest['build_id'],
               'source_fingerprint': manifest['source_fingerprint'], 'captured_source_verified': True,
               'verified_at': datetime.now(timezone.utc).isoformat(), 'binary_sha256': {
                   name: cleanup.hashlib.sha256((binaries / name).read_bytes()).hexdigest()
                   for name in ('ChecklistApp', 'ChecklistService', 'checklist')}}
    return test.write(capture, 'build-verification.json', json.dumps(receipt).encode())


def sign_fixture_stage(capture):
    bundle = capture / 'Checklist.app'
    codesign = '/usr/bin/codesign'
    for name in ('ChecklistApp', 'ChecklistService', 'checklist'):
        binary = bundle / 'Contents/MacOS' / name
        shutil.copyfile('/usr/bin/true', binary)
        if name != 'ChecklistApp':
            subprocess.run([codesign, '--force', '--sign', '-', '--timestamp=none',
                            '--identifier', 'org.checklist.' + name, str(binary)],
                           capture_output=True, check=True)
    subprocess.run([codesign, '--force', '--sign', '-', '--timestamp=none',
                    '--identifier', 'org.checklist.app', str(bundle)],
                   capture_output=True, check=True)
    subprocess.run([codesign, '--verify', '--deep', '--strict', str(bundle)],
                   capture_output=True, check=True)


def fixture_ticket_binding(keys):
    return {'project_id': '00000000-0000-0000-0000-000000000001',
            'tickets': {key: f'00000000-0000-0000-0000-{int(key.rsplit("-", 1)[1]) + 1:012}' for key in keys}}


def fixture_ticket_status(statuses):
    def read(keys):
        binding = fixture_ticket_binding(keys)
        return {key: {'project_id': binding['project_id'], 'id': binding['tickets'][key],
                      'status_category': statuses[key]} for key in keys if key in statuses}
    return read


class CleanScratchTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix='checklist-clean-scratch-test-', dir=Path('/tmp').resolve())
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name).resolve()
        location = patch.object(publication, 'publication_path', return_value=self.root / 'publication.lock')
        location.start(); self.addCleanup(location.stop)
        self.assertFalse(any(path.name == 'scratchpad' for path in self.root.parents))
        caller = patch.dict(os.environ, {'CODEX_THREAD_ID': 'session', 'CLAUDE_SESSION_ID': '', 'CLAUDE_CODE_SESSION_ID': '', 'CHECKLIST_SESSION_ID': ''})
        caller.start();self.addCleanup(caller.stop)
        self.repo = self.root / 'retained';self.repo.mkdir()
        self.package = b'let package = Package(name: "Checklist")\n'
        (self.repo / 'Package.swift').write_bytes(self.package)
        (self.repo / 'source.py').write_bytes(b'old source\n')
        historical = cleanup.blob_id(self.repo / 'source.py')
        (self.repo / 'source.py').write_bytes(b'new source\n')
        # Inject retained object identities: these fixtures never invoke Git.
        self.objects = {historical, cleanup.blob_id(self.repo / 'source.py'),
                        cleanup.blob_id(self.repo / 'Package.swift')}
        self.sessions = self.root / 'sessions';self.sessions.mkdir()
        self.qualification = self.root / 'qualification';self.qualification.mkdir()
        self.installed = self.root / 'installed.json'
        self.fingerprint = 'a' * 64
        self.installed.write_text(json.dumps({'source_fingerprint': self.fingerprint}))
        self.now = time.time() + 7200  # Age fixture ctimes without changing the machine clock.
        self.trash = self.root / 'trash';self.trash.mkdir()

    def item(self, name='copy', host='-Users-Checklist', qualification=False, session='session'):
        path = self.qualification / name if qualification else self.sessions / host / session / 'scratchpad' / name
        path.mkdir(parents=True)
        return path

    def mark(self, root, session='session', release=False):
        if release and cleanup.read_marker(root) is None:
            cleanup.write_marker(root, session, 'fixture persistent workspace')
        return cleanup.write_marker(root, session, 'fixture persistent workspace', release)

    def write(self, root, path, contents=b'generated'):
        target = root / path;target.parent.mkdir(parents=True, exist_ok=True);target.write_bytes(contents)
        return target

    def plan(self, item, **kwargs):
        return cleanup.plan(item, kwargs.pop('kind', 'session'), self.objects,
                            kwargs.pop('processes', []), kwargs.pop('fingerprint', self.fingerprint),
                            now=kwargs.pop('now', self.now), **kwargs)

    def run_cleanup(self, apply=False, **kwargs):
        output = io.StringIO()
        # Inject temporary Trash; native Trash is never called by any test.
        with redirect_stdout(output), patch.dict(os.environ, CHECKLIST_TRASH_DIR=str(self.trash)), \
             patch.object(cleanup, 'git_objects', return_value=self.objects):
            result = cleanup.clean(self.sessions, self.qualification, self.repo, self.installed,
                                   apply=apply, process_reader=kwargs.pop('process_reader', lambda: []),
                                   clock=lambda: self.now, session_id=kwargs.pop('session_id', 'session'), **kwargs)
        return result, [json.loads(line) for line in output.getvalue().splitlines()]

    def cli(self):
        return ['clean_scratch.py', '--session-id', 'session', '--sessions-root', str(self.sessions),
                '--qualification-root', str(self.qualification), '--repo', str(self.repo),
                '--installed-info', str(self.installed)]

    def test_preview_counts_history_build_unknown_and_git_metadata_without_mutation(self):
        item = self.item()
        self.write(item, 'src/source.py', b'old source\n')
        self.write(item, '.build/output.o', b'1234')
        self.write(item, 'notes.md', b'unique notes')
        self.write(item, 'src/.git/config', b'unique git')
        before = cleanup.inventory(item)
        result, records = self.run_cleanup()
        self.assertEqual(result, 0)
        self.assertEqual(cleanup.inventory(item), before)
        record = records[0]
        self.assertEqual(record['build_bytes'], 4)
        self.assertEqual(record['git_redundant_source_bytes'], len(b'old source\n'))
        self.assertEqual(record['kept_bytes'], len(b'unique notesunique git'))
        self.assertEqual(sum(record[key] for key in ['build_bytes', 'git_redundant_source_bytes', 'kept_bytes']), record['total_bytes'])
        self.assertEqual(list(self.trash.iterdir()), [])

    def test_apply_moves_only_recoverable_bytes_and_is_repeatable(self):
        item = self.item()
        source = self.write(item, 'src/source.py', b'old source\n')
        build = self.write(item, '.build/output.o')
        note = self.write(item, 'report.md', b'private report')
        modified = self.write(item, 'src/Package.swift', b'modified source')
        result, records = self.run_cleanup(apply=True)
        self.assertEqual(result, 0)
        self.assertFalse(source.exists());self.assertFalse(build.exists())
        self.assertEqual(note.read_bytes(), b'private report')
        self.assertEqual(modified.read_bytes(), b'modified source')
        self.assertEqual(len([r for r in records if r['action'] == 'trash_move']), 2)
        trashed_files = [p for p in self.trash.rglob('*') if p.is_file()]
        self.assertEqual(sorted(p.read_bytes() for p in trashed_files), [b'generated', b'old source\n'])
        self.assertEqual(self.run_cleanup(apply=True)[0], 0)
        self.assertEqual(len(list(self.trash.iterdir())), 2)

    def test_running_cwd_executable_open_file_or_argument_skips_entire_item(self):
        item = self.item();self.write(item, '.build/object')
        for path in [item, item / '.build/executable', item / 'open.txt', item / 'source']:
            with self.subTest(path=path):
                decision = self.plan(item, processes=[path])
                self.assertIn('running process', decision['reason'])
                self.assertEqual(decision['moves'], [])
        self.assertTrue(self.plan(item, processes=[Path(str(item) + '-other/file')])['moves'])

    def test_process_reader_parses_lsof_and_absolute_arguments(self):
        item = self.item()
        lsof = subprocess.CompletedProcess([], 0, stdout=f'p10\nn{item}/open.txt\nn{item}\n', stderr='')
        command = f'/usr/bin/swift --scratch-path={item}/.build "{item}/space file"\n'
        with patch.object(cleanup.subprocess, 'run', return_value=lsof), \
             patch.object(cleanup.subprocess, 'check_output', return_value=command):
            paths = cleanup.running_paths()
        for value in [item, item / 'open.txt', item / '.build', item / 'space file']:
            self.assertIn(value, paths)

    def test_process_paths_are_deduplicated_and_match_exact_candidate_ancestors(self):
        item = self.item()
        other = Path(str(item) + '-other')
        paths = [item / '.build/output', item / 'source', other / 'file']
        self.assertEqual(cleanup.used_items(paths, [item, item / '.build', other]),
                         {item, item / '.build', other})
        self.assertEqual(cleanup.used_items(paths[2:], [item]), set())
        lsof = subprocess.CompletedProcess([], 0, stdout=(f'p10\nn{item}/source\n' * 10), stderr='')
        with patch.object(cleanup.subprocess, 'run', return_value=lsof), \
             patch.object(cleanup.subprocess, 'check_output', return_value=f'{item}/source\n'):
            self.assertEqual(cleanup.running_paths(), [(item / 'source').resolve()])

    def test_lsof_non_utf8_name_matches_device_and_inode_in_preview_and_apply(self):
        worker, control = self.item('native-identity'), self.item('unrelated')
        payload = self.write(worker, 'payload')
        self.write(control, 'payload')
        self.now = time.time() + 8 * 86400
        metadata = payload.stat()
        # Darwin APFS refuses invalid UTF-8 names (EILSEQ). Exercise the
        # sampler's binary stream with bytes that cannot spell either root.
        observed = os.fsencode(worker.parent) + b'/from-lsof-\xff/payload'
        output = (f'p10\0\nf3\0D0x{metadata.st_dev:x}\0i{metadata.st_ino}\0n'.encode()
                  + observed + b'\0\n')
        result = subprocess.CompletedProcess([], 0, stdout=output, stderr=b'')
        with patch.object(cleanup.subprocess, 'run', return_value=result), \
             patch.object(cleanup.subprocess, 'check_output', return_value=b''):
            processes = cleanup.running_paths()
        self.assertEqual(cleanup.used_items(processes, [worker, control]), set())
        self.assertEqual(cleanup.used_items(processes, [worker], entries=cleanup.inventory(worker)), {worker})
        other_device = cleanup.ProcessSnapshot([], [(metadata.st_dev + 1, metadata.st_ino)])
        self.assertEqual(cleanup.used_items(other_device, [worker], entries=cleanup.inventory(worker)), set())
        for preview_pool in (None, cleanup.preview_executor):
            with self.subTest(preview_pool=preview_pool):
                code, rows = self.run_cleanup(process_reader=lambda: processes, preview_pool=preview_pool)
                self.assertEqual(code, 0, rows)
                by_path = {row['path']: row for row in rows}
                self.assertIn('running process', by_path[str(worker)]['reason'])
                self.assertEqual(by_path[str(control)]['eligible_paths'], [str(control)])
        code, rows = self.run_cleanup(apply=True, process_reader=lambda: processes)
        self.assertEqual(code, 0, rows)
        self.assertEqual([row['source'] for row in rows if row['action'] == 'trash_move'], [str(control)])
        self.assertTrue(payload.is_file())

    def test_lsof_ambiguous_name_without_full_identity_holds_every_possible_match(self):
        newline = self.item('worker\nname')
        slash = self.item('worker\\nname')
        control = self.item('unrelated')
        for folder in (newline, slash, control):
            self.write(folder, 'payload')
        self.now = time.time() + 8 * 86400
        # No inode for the first record and no device for the second. A
        # literal backslash and escaped newline both match the display hint.
        first = os.fsencode(slash / 'payload')
        second = os.fsencode(newline.parent) + b'/worker\xffname/payload'
        output = b'p10\0\nf3\0D0x100000e\0n' + first + b'\0\nfcwd\0i42\0n' + second + b'\0\n'
        result = subprocess.CompletedProcess([], 0, stdout=output, stderr=b'')
        with patch.object(cleanup.subprocess, 'run', return_value=result), \
             patch.object(cleanup.subprocess, 'check_output', return_value=b''):
            processes = cleanup.running_paths()
        code, rows = self.run_cleanup(apply=True, process_reader=lambda: processes)
        self.assertEqual(code, 0, rows)
        self.assertEqual([row['source'] for row in rows if row['action'] == 'trash_move'], [str(control)])
        for folder in (newline, slash):
            self.assertTrue((folder / 'payload').is_file())
            self.assertIn('running process', next(row['reason'] for row in rows
                                                   if row.get('path') == str(folder)))

    def test_process_path_resolution_matches_individual_resolution(self):
        item = self.item()
        payload = self.write(item, 'src/file')
        alias = self.root / 'alias'
        alias.symlink_to(item / 'src', target_is_directory=True)
        leaf = self.root / 'leaf'
        leaf.symlink_to(alias / payload.name)
        broken = self.root / 'broken'
        broken.symlink_to(alias / 'absent')
        loop = self.root / 'loop'
        loop.symlink_to(loop)
        paths = {str(path) for path in (payload, alias, alias / 'file', alias / '..' / 'missing',
                                       leaf, broken, broken / '..', Path('/'), loop, loop / 'file')}
        expected = [Path(name).resolve() for name in sorted(paths)]
        self.assertEqual(cleanup.resolved_process_paths(paths), expected)

    def test_process_inspection_failure_refuses_all_moves(self):
        item = self.item();self.write(item, '.build/object')
        with self.assertRaisesRegex(ValueError, 'inspection incomplete'):
            self.run_cleanup(apply=True, process_reader=lambda: (_ for _ in ()).throw(ValueError('inspection incomplete')))
        self.assertTrue((item / '.build/object').exists())
        lsof = subprocess.CompletedProcess([], 1, stdout='', stderr='permission denied')
        with patch.object(cleanup.subprocess, 'run', return_value=lsof):
            with self.assertRaisesRegex(ValueError, 'inspection incomplete'):
                cleanup.running_paths()

    def test_recent_file_directory_or_preserved_mtime_with_new_ctime_skips(self):
        item = self.item();file = self.write(item, '.build/object')
        for changed in [file, file.parent, item]:
            with self.subTest(changed=changed):
                os.utime(changed, (self.now - 20 * 60, self.now - 20 * 60))
                self.assertIn('last 45 minutes', self.plan(item)['reason'])
                os.utime(changed, (1, 1))
        # Fresh copies with rsync-preserved old mtime are still in use/recent.
        self.assertIn('last 45 minutes', self.plan(item, now=time.time())['reason'])
        self.assertEqual(self.plan(item, now=self.now)['build_bytes'], len(b'generated'))

    def test_symlink_and_special_files_are_kept_and_targets_never_walked(self):
        item = self.item();outside = self.root / 'outside';outside.mkdir()
        self.write(outside, 'secret', b'unique')
        (item / '.build').symlink_to(outside, target_is_directory=True)
        (item / 'source.py').symlink_to(self.repo / 'source.py')
        os.mkfifo(item / 'pipe')
        result, records = self.run_cleanup(apply=True)
        self.assertEqual(result, 0);self.assertEqual(records[0]['eligible_paths'], [])
        self.assertEqual((outside / 'secret').read_bytes(), b'unique')
        self.assertTrue((item / '.build').is_symlink())
        self.assertTrue(stat_mode_fifo(item / 'pipe'))

    def test_discovery_does_not_follow_host_session_scratchpad_or_item_links(self):
        outside = self.root / 'outside';outside.mkdir()
        (self.sessions / 'Checklist-link').symlink_to(outside, target_is_directory=True)
        item = self.item();self.write(item, '.build/object')
        (item.parent / 'linked-item').symlink_to(outside, target_is_directory=True)
        (item.parent.parent.parent / 'linked-session').symlink_to(item.parent.parent, target_is_directory=True)
        other = self.sessions / 'Other';(other / 'session').mkdir(parents=True)
        (other / 'session/scratchpad').symlink_to(item.parent, target_is_directory=True)
        found = list(cleanup.candidates(self.sessions, self.qualification, 'session'))
        self.assertEqual({p.name for p, _ in found}, {'copy', 'linked-item'})
        self.assertIn('symbolic link', self.plan(item.parent / 'linked-item')['reason'])

    def test_spare_requires_own_checklist_package_not_sibling_or_name(self):
        owned = self.item('owned', 'spare-one')
        self.write(owned, 'src/Package.swift', self.package);self.write(owned, '.build/object')
        unknown = self.item('Checklist-named', 'spare-one');self.write(unknown, '.build/object')
        other = self.item('other', 'spare-one');self.write(other, 'Package.swift', b'name: "Other"')
        self.write(other, '.build/object')
        result, records = self.run_cleanup(apply=True)
        self.assertEqual(result, 0)
        self.assertFalse((owned / '.build').exists())
        for path in [unknown, other]:
            self.assertTrue((path / '.build/object').exists())
            self.assertIn('no retained Checklist package', next(r['reason'] for r in records if r.get('path') == str(path)))

    def test_qualification_runs_are_scanned_and_latest_fingerprint_kept(self):
        old = self.item('old', qualification=True);self.mark(old, release=True);self.write(old, '.build/object')
        latest = self.item('latest', qualification=True);self.mark(latest, release=True);self.write(latest, '.build/object')
        self.write(latest, 'capture-manifest.json', json.dumps({'source_fingerprint': self.fingerprint}).encode())
        result, records = self.run_cleanup(apply=True)
        self.assertEqual(result, 0);self.assertFalse((old / '.build').exists())
        self.assertTrue((latest / '.build/object').exists())
        self.assertIn('latest installed round', next(r['reason'] for r in records if r.get('path') == str(latest)))

    def qualification_run(self, name='run', fingerprint='b' * 64, release=True):
        root = self.item(name, qualification=True)
        cleanup.mark_qualification(root, fingerprint, 'disposable qualification fixture')
        if release:
            cleanup.write_marker(root, 'session', release=True)
        self.write(root, 'store/checklist.sqlite', b'copied-store-not-in-git')
        self.write(root, 'store/objects/object', b'copied-managed-object')
        return root

    def test_obsolete_released_run_previews_and_trashes_whole_copied_store(self):
        root = self.qualification_run()
        before = cleanup.inventory(root)
        result, records = self.run_cleanup()
        self.assertEqual(result, 0)
        self.assertEqual(cleanup.inventory(root), before)
        self.assertEqual(records[0]['eligible_paths'], [str(root)])
        self.assertEqual(records[0]['qualification_bytes'], records[0]['total_bytes'])
        result, records = self.run_cleanup(apply=True)
        self.assertEqual(result, 0)
        self.assertFalse(root.exists())
        self.assertEqual(len([r for r in records if r['action'] == 'trash_move']), 1)
        copied = next(self.trash.rglob('checklist.sqlite'))
        self.assertEqual(copied.read_bytes(), b'copied-store-not-in-git')

    def test_latest_root_identity_and_unknown_installed_identity_retain_stores(self):
        root = self.qualification_run(fingerprint=self.fingerprint)
        result, records = self.run_cleanup(apply=True)
        self.assertEqual(result, 0)
        self.assertIn('latest installed round', records[0]['reason'])
        self.assertEqual(records[0]['eligible_paths'], [])
        self.assertTrue((root / 'store/checklist.sqlite').exists())
        self.installed.write_text('{}')
        self.assertEqual(self.run_cleanup(apply=True)[1][0]['eligible_paths'], [])

    def test_qualification_retirement_keeps_active_recent_running_and_explicit_runs(self):
        root = self.qualification_run(release=False)
        self.assertIn('persistent workspace', self.plan(root, kind='qualification')['reason'])
        cleanup.write_marker(root, 'session', release=True)
        for options, reason in [({'now': time.time()}, 'last 45 minutes'),
                                ({'processes': [root / 'store/checklist.sqlite']}, 'running process'),
                                ({'keep': [root]}, 'explicitly retained')]:
            with self.subTest(reason=reason):
                decision = self.plan(root, kind='qualification', **options)
                self.assertEqual(decision['moves'], [])
                self.assertIn(reason, decision['reason'])

    def test_qualification_retirement_keeps_nested_workspaces_latest_receipts_and_links(self):
        for case in ['nested', 'latest', 'link', 'git']:
            with self.subTest(case=case):
                root = self.qualification_run(case)
                if case == 'nested':
                    nested = root / 'persistent';nested.mkdir();self.mark(nested)
                elif case == 'latest':
                    self.write(root, 'nested/build-info.json', json.dumps({'source_fingerprint': self.fingerprint}).encode())
                elif case == 'link':
                    (root / 'outside').symlink_to(self.repo)
                else:
                    self.write(root, '.git/config', b'preserve')
                self.assertEqual(self.plan(root, kind='qualification')['moves'], [])

    def test_unmarked_qualification_with_link_retains_link_and_store(self):
        root = self.item('unknown', qualification=True)
        self.write(root, 'store/checklist.sqlite', b'unknown-store')
        outside = self.root / 'outside';outside.mkdir();self.write(outside, 'file', b'not counted')
        (root / 'link').symlink_to(outside)
        before = cleanup.inventory(root)
        self.assertEqual(self.run_cleanup()[1][0]['eligible_paths'], [])  # Under seven days.
        self.now += 8 * 24 * 60 * 60
        for apply in [False, True]:
            result, records = self.run_cleanup(apply=apply, include_released=True)
            self.assertEqual(result, 0)
            self.assertEqual(len(records), 1)
            self.assertTrue(records[0]['unmarked'])
            self.assertGreater(records[0]['age_seconds'], 7 * 24 * 60 * 60)
            self.assertEqual(records[0]['total_bytes'], sum(e[3] for e in before.values() if not stat.S_ISDIR(e[2])))
            self.assertEqual(records[0]['eligible_paths'], [])
            self.assertIn('contains links', records[0]['reason'])
            self.assertEqual(cleanup.inventory(root), before)
        self.assertEqual(list(self.trash.iterdir()), [])

    def test_qualification_marker_binds_owner_and_fingerprint_across_release_and_reuse(self):
        root = self.qualification_run(release=False)
        with patch.dict(os.environ, CODEX_THREAD_ID='foreign'):
            with self.assertRaisesRegex(ValueError, 'owning session'):
                cleanup.mark_qualification(root, 'c' * 64, 'foreign')
        for value in ['round-28', 'A' * 64, None]:
            with self.assertRaisesRegex(ValueError, 'fingerprint'):
                cleanup.mark_qualification(root, value, 'invalid')
        cleanup.write_marker(root, 'session', release=True)
        cleanup.write_marker(root, 'session', 'reused')
        marker = cleanup.read_marker(root)
        self.assertEqual(marker['source_fingerprint'], 'b' * 64)
        self.assertFalse(marker['released'])
        with patch.dict(os.environ, {'CODEX_THREAD_ID': '', 'CLAUDE_SESSION_ID': '', 'CLAUDE_CODE_SESSION_ID': '', 'CHECKLIST_SESSION_ID': ''}):
            with self.assertRaisesRegex(ValueError, 'session unknown'):
                cleanup.mark_qualification(root, 'b' * 64, 'missing owner')
        with self.assertRaisesRegex(ValueError, 'override'):
            cleanup.mark_qualification(root, 'b' * 64, 'wrong owner', 'foreign')

    def test_caller_identity_sources_and_refusal_preserve_markers(self):
        root = self.qualification_run(release=False)
        before = (root / cleanup.WORKSPACE_MARKER).read_bytes()
        for environment, explicit in [({}, 'session'), ({'CODEX_THREAD_ID': 'session'}, None),
                                      ({'CLAUDE_SESSION_ID': 'session'}, None),
                                      ({'CHECKLIST_SESSION_ID': 'session'}, None)]:
            with self.subTest(environment=environment), patch.dict(os.environ, environment, clear=True):
                cleanup.mark_qualification(root, 'b' * 64, 'disposable qualification fixture', explicit)
                self.assertEqual(cleanup.read_marker(root)['session_id'], 'session')
        before = (root / cleanup.WORKSPACE_MARKER).read_bytes()
        for environment, explicit in [({}, None), ({'CHECKLIST_SESSION_ID': 'session'}, 'other'),
                                      ({'CODEX_THREAD_ID': 'session'}, 'other'),
                                      ({'CHECKLIST_SESSION_ID': 'invalid/session'}, None)]:
            with self.subTest(environment=environment), patch.dict(os.environ, environment, clear=True):
                with self.assertRaises(ValueError):
                    cleanup.mark_qualification(root, 'c' * 64, 'must not change', explicit)
                self.assertEqual((root / cleanup.WORKSPACE_MARKER).read_bytes(), before)
        with patch.dict(os.environ, {'CHECKLIST_SESSION_ID': 'session'}, clear=True), \
             patch.object(sys, 'argv', ['clean_scratch.py', '--mark', str(root), '--purpose', 'env owner', '--ticket', 'CL-1']), \
             redirect_stdout(io.StringIO()):
            self.assertEqual(cleanup.main(), 0)
            self.assertEqual(cleanup.read_marker(root)['session_id'], 'session')

    def test_new_qualification_run_fences_installed_change_before_trash(self):
        root = self.qualification_run()
        calls = 0
        def reader():
            nonlocal calls
            calls += 1
            if calls == 2:
                self.installed.write_text(json.dumps({'source_fingerprint': 'c' * 64}))
            return []
        result, records = self.run_cleanup(apply=True, process_reader=reader)
        self.assertEqual(result, 1)
        self.assertTrue(root.exists())
        self.assertIn('installed round changed', records[-1]['reason'])

    def test_qualification_marker_cli_and_corrupt_or_linked_roots_fail_closed(self):
        root = self.item('marked-by-cli', qualification=True)
        with patch.object(sys, 'argv', self.cli() + ['--mark', str(root),
                '--purpose', 'qualification', '--source-fingerprint', 'b' * 64, '--ticket', 'CL-1']), redirect_stdout(io.StringIO()):
            self.assertEqual(cleanup.main(), 0)
        self.assertEqual(cleanup.read_marker(root)['source_fingerprint'], 'b' * 64)
        linked = self.qualification / 'linked';linked.symlink_to(root)
        self.assertNotIn(linked, [p for p, _ in cleanup.candidates(self.sessions, self.qualification, 'session')])
        (root / cleanup.WORKSPACE_MARKER).write_text('{')
        result, records = self.run_cleanup(apply=True)
        self.assertEqual(result, 1)
        self.assertEqual(records[0]['action'], 'kept_error')
        self.assertTrue(root.exists())
        self.assertEqual(list(self.trash.iterdir()), [])

    def test_latest_round_in_session_copy_and_explicit_copy_both_kept(self):
        for receipt in ['capture-manifest.json', 'source-manifest.json', 'build-info.json']:
            with self.subTest(receipt=receipt):
                item = self.item(receipt)
                self.write(item, '.local/capture/' + receipt, json.dumps({'source_fingerprint': self.fingerprint}).encode())
                self.write(item, '.build/object')
                self.assertEqual(self.plan(item)['moves'], [])
        explicit = self.item('explicit');self.write(explicit, '.build/object')
        self.assertEqual(self.plan(explicit, keep=[explicit / 'source'])['moves'], [])
        self.assertEqual(self.plan(explicit, keep=[explicit.parent])['moves'], [])
        self.assertTrue(self.plan(explicit, keep=[Path(str(explicit) + '-other')])['moves'])

    def test_missing_or_malformed_installed_identity_retains_all(self):
        item = self.item();self.write(item, '.build/object')
        for payload in ['{}', '{', '{"source_fingerprint": 123}']:
            self.installed.write_text(payload)
            result, records = self.run_cleanup(apply=True)
            self.assertEqual(result, 0);self.assertIn('identity unavailable', records[0]['reason'])
            self.assertTrue((item / '.build/object').exists())
        self.installed.unlink()
        self.assertIsNone(cleanup.installed_fingerprint(self.installed))

    def test_malformed_capture_receipt_is_retained(self):
        item = self.item();self.write(item, 'capture-manifest.json', b'{')
        self.write(item, '.build/object')
        self.assertIn('unreadable build identity', self.plan(item)['reason'])

    def test_persistent_ws_slots_keep_warm_builds_but_ordinary_copy_can_clean(self):
        for name in ['ws1', 'wsp2', 'wsreview3']:
            with self.subTest(name=name):
                item = self.item(name);self.write(item, 'src/Package.swift', self.package)
                self.write(item, '.build/object')
                self.assertIn('unmarked legacy persistent workspace', self.plan(item)['reason'])
                self.assertEqual(self.plan(item)['moves'], [])
        ordinary = self.item('review-copy');self.write(ordinary, 'src/Package.swift', self.package)
        self.write(ordinary, '.build/object')
        self.assertTrue(self.plan(ordinary)['moves'])

    def test_nested_persistent_slot_retains_its_whole_scratch_item(self):
        item = self.item('round')
        self.write(item, 'slots/ws1/src/Package.swift', self.package)
        self.write(item, 'slots/ws1/.build/object')
        self.assertIn('unmarked legacy persistent workspace', self.plan(item)['reason'])
        self.assertEqual(self.plan(item)['moves'], [])

    def test_marked_workspaces_of_any_name_direct_or_nested_keep_source_and_warm_build(self):
        for prefix in ['', 'slots/']:
            for name in ['rv1', 'rv2', 'rv3', 'rw-current', 'arbitrary-name']:
                with self.subTest(prefix=prefix, name=name):
                    item = self.item(('direct-' if not prefix else 'nested-') + name)
                    workspace = item / prefix / name if prefix else item
                    self.write(workspace, 'src/source.py', b'old source\n')
                    self.write(workspace, '.build/object')
                    self.mark(workspace)
                    before = cleanup.inventory(item)
                    result, records = self.run_cleanup(apply=True)
                    self.assertEqual(result, 0)
                    record = next(r for r in records if r.get('path') == str(item))
                    self.assertIn('persistent workspace marker', record['reason'])
                    self.assertEqual(record['eligible_paths'], [])
                    self.assertEqual(record['kept_bytes'], record['total_bytes'])
                    self.assertEqual(cleanup.inventory(item), before)

    def test_other_session_unmarked_idle_item_never_selected_even_with_released_scan(self):
        foreign = self.item('idle', session='other-session')
        self.write(foreign, 'src/source.py', b'old source\n');self.write(foreign, '.build/object')
        own = self.item('own');self.write(own, '.build/object')
        for include in [False, True]:
            with self.subTest(include_released=include):
                found = list(cleanup.candidates(self.sessions, self.qualification, 'session', include))
                self.assertEqual(found, [(own, 'session')])
                with patch.object(cleanup, 'inventory', wraps=cleanup.inventory) as inspected:
                    self.assertEqual(self.run_cleanup(include_released=include)[0], 0)
                self.assertNotIn(foreign, [c.args[0] for c in inspected.call_args_list])
        self.assertEqual(self.run_cleanup(apply=True, include_released=True)[0], 0)
        self.assertTrue((foreign / '.build/object').exists())

    def test_released_marker_allows_cleanup_but_does_not_bypass_quiet_or_process_rules(self):
        item = self.item('rv1');self.write(item, 'src/source.py', b'old source\n')
        self.write(item, '.build/object');self.mark(item)
        self.assertEqual(self.plan(item)['moves'], [])
        self.mark(item, release=True)
        self.assertTrue(self.plan(item)['moves'])
        self.assertIn('last 45 minutes', self.plan(item, now=time.time())['reason'])
        self.assertIn('running process', self.plan(item, processes=[item])['reason'])
        self.assertEqual(self.run_cleanup(apply=True)[0], 0)
        self.assertFalse((item / '.build/object').exists())
        self.assertFalse((item / 'src/source.py').exists())
        self.assertFalse(item.exists())  # Explicit root release retires the whole tree (CL-367).

    def test_foreign_root_requires_owning_sessions_release_and_explicit_scan(self):
        foreign = self.item('rv1', session='other-session')
        self.write(foreign, '.build/object');self.mark(foreign, session='other-session')
        self.assertEqual(list(cleanup.candidates(self.sessions, self.qualification, 'session', True)), [])
        self.mark(foreign, session='other-session', release=True)
        self.assertEqual(list(cleanup.candidates(self.sessions, self.qualification, 'session')), [])
        self.assertEqual(list(cleanup.candidates(self.sessions, self.qualification, 'session', True)), [(foreign, 'session')])
        self.assertEqual(self.run_cleanup(apply=True, include_released=True)[0], 0)
        self.assertFalse((foreign / '.build/object').exists())
        # A purported release by an unrelated session is not the folder owner's release.
        foreign.mkdir()
        self.write(foreign, cleanup.WORKSPACE_MARKER, json.dumps({'version': 1, 'session_id': 'intruder',
                   'purpose': 'wrong owner', 'released': True}).encode())
        self.assertEqual(list(cleanup.candidates(self.sessions, self.qualification, 'session', True)), [])

    def test_nested_or_ancestor_marker_protects_even_under_released_root(self):
        item = self.item('round');self.mark(item, release=True)
        self.write(item, 'slots/rv1/.build/object');self.mark(item / 'slots/rv1')
        self.assertEqual(self.plan(item)['moves'], [])
        # Direct plan calls on a descendant must also respect its workspace root.
        self.assertEqual(self.plan(item / 'slots/rv1/.build')['moves'], [])

    def test_invalid_linked_and_unreadable_markers_fail_closed(self):
        item = self.item();self.write(item, '.build/object')
        marker = item / cleanup.WORKSPACE_MARKER
        for value in ['{', '[]', '{"released": true}',
                      '{"version": 1, "session_id": "session", "purpose": "build", "released": "true"}']:
            with self.subTest(value=value):
                marker.write_text(value)
                self.assertEqual(self.plan(item)['moves'], [])
                self.assertIn('invalid/unreadable workspace marker', self.plan(item)['reason'])
        marker.unlink();marker.symlink_to(self.installed)
        self.assertEqual(self.plan(item)['moves'], [])
        with self.assertRaisesRegex(ValueError, 'invalid workspace marker'):
            self.mark(item, release=True)

    def test_mark_and_release_commands_keep_owner_and_require_purpose(self):
        item = self.item('rv2')
        argv = self.cli()
        for mode in [['--mark', str(item), '--purpose', 'review slot', '--ticket', 'CL-7'], ['--release', str(item)]]:
            with patch.object(sys, 'argv', argv + mode), redirect_stdout(io.StringIO()), \
                 patch.object(cleanup, 'git_objects', side_effect=AssertionError('marker command used Git')):
                self.assertEqual(cleanup.main(), 0)
        value = cleanup.read_marker(item)
        self.assertGreater(value.pop('pre_release_marker_ns'), 0)
        self.assertEqual(value.pop('workspace_identity'), cleanup.workspace_identity(item))
        self.assertEqual(value, {'version': 1, 'session_id': 'session', 'purpose': 'review slot', 'released': True,
                                 'tickets': ['CL-7'], 'release_origin': 'owner'})
        with self.assertRaisesRegex(ValueError, 'another scratch session'):
            cleanup.write_marker(item, 'foreign', release=True)
        with self.assertRaisesRegex(ValueError, 'nonblank'):
            cleanup.write_marker(item, 'session', ' ')
        unmarked = self.item('unmarked')
        with self.assertRaisesRegex(ValueError, 'before releasing'):
            cleanup.write_marker(unmarked, 'session', release=True)
        self.mark(item)  # Reusing a released slot protects it again.
        self.assertFalse(cleanup.read_marker(item)['released'])

    def test_legacy_ws_migration_is_reported_and_release_is_explicit(self):
        for name in ['ws1', 'wsp2', 'wsreview3']:
            item = self.item(name);self.write(item, 'src/source.py', b'old source\n')
            self.write(item, '.build/object')
            result, records = self.run_cleanup()
            self.assertEqual(result, 0)
            self.assertIn('unmarked legacy persistent workspace', next(r['reason'] for r in records if r['path'] == str(item)))
            self.mark(item);self.assertEqual(self.plan(item)['moves'], [])
            self.mark(item, release=True);self.assertTrue(self.plan(item)['moves'])

    def test_qualification_requires_marker_ownership_or_explicit_released_scan(self):
        unknown = self.item('unknown', qualification=True);self.write(unknown, '.build/object')
        foreign = self.item('foreign', qualification=True);self.write(foreign, '.build/object')
        self.mark(foreign, session='other-session', release=True)
        own = self.item('own', qualification=True);self.mark(own, release=True)
        self.assertEqual(set(cleanup.candidates(self.sessions, self.qualification, 'session')),
                         {(own, 'qualification'), (unknown, 'qualification')})
        found = list(cleanup.candidates(self.sessions, self.qualification, 'session', True))
        self.assertEqual({p for p, _ in found}, {own, foreign, unknown})
        with self.assertRaisesRegex(ValueError, 'owning session'):
            cleanup.write_marker(foreign, 'session', release=True)

    def test_foreign_release_revoked_before_apply_stops_cleanup(self):
        item = self.item('rv3', session='other-session');self.write(item, '.build/object')
        self.mark(item, session='other-session', release=True)
        calls = 0
        def reader():
            nonlocal calls
            calls += 1
            if calls == 2:
                self.mark(item, session='other-session')
            return []
        result, records = self.run_cleanup(apply=True, include_released=True, process_reader=reader)
        self.assertEqual(result, 1)
        self.assertTrue((item / '.build/object').exists())
        self.assertIn('ownership/release changed', records[0]['reason'])

    def test_unknown_caller_refuses_cleanup_without_git_or_inventory(self):
        with patch.object(cleanup, 'git_objects', side_effect=AssertionError('Git before caller validation')):
            with self.assertRaisesRegex(ValueError, 'caller session unknown'):
                cleanup.clean(self.sessions, self.qualification, self.repo, self.installed)

    def test_retained_git_object_query_uses_reachable_history_only(self):
        result = (b'a' * 40 + b' path\n' + b'b' * 40 + b'\n')
        with patch.object(cleanup.subprocess, 'check_output', return_value=result) as reader:
            self.assertEqual(cleanup.git_objects(self.repo), {'a' * 40, 'b' * 40})
        self.assertEqual(reader.call_args.args[0], ['git', '-C', str(self.repo), 'rev-list', '--objects', '--all'])

    def test_legacy_ws_without_src_is_still_kept_for_migration(self):
        item = self.item('wsp7');self.write(item, '.build/object')
        self.assertIn('unmarked legacy persistent workspace', self.plan(item)['reason'])
        self.assertEqual(self.plan(item)['moves'], [])

    def test_session_symlinks_are_never_followed_even_with_released_scan(self):
        item = self.item('released');self.mark(item, release=True);self.write(item, '.build/object')
        alias = item.parent.parent.parent / 'alias'
        alias.symlink_to(item.parent.parent, target_is_directory=True)
        with patch.object(cleanup, 'in_scope', wraps=cleanup.in_scope) as scope:
            self.assertEqual(list(cleanup.candidates(self.sessions, self.qualification, 'session', True)), [(item, 'session')])
        self.assertFalse(any('alias' in c.args[0].parts for c in scope.call_args_list))

    def test_empty_scope_invokes_neither_git_nor_process_inspection(self):
        self.item('foreign', session='other-session')
        with patch.object(cleanup, 'git_objects', side_effect=AssertionError('Git outside scope')):
            with redirect_stdout(io.StringIO()):
                self.assertEqual(cleanup.clean(self.sessions, self.qualification, self.repo, self.installed,
                                 session_id='session', process_reader=lambda: self.fail('process inspection outside scope')), 0)

    def test_cli_cannot_select_another_sessions_identity(self):
        with patch.object(sys, 'argv', ['clean_scratch.py', '--preview', '--session-id', 'other-session']), \
             patch('sys.stderr', io.StringIO()):
            with self.assertRaises(SystemExit) as error:
                cleanup.main()
            self.assertEqual(error.exception.code, 2)
        with patch.dict(os.environ, {'CODEX_THREAD_ID': '', 'CLAUDE_SESSION_ID': '', 'CLAUDE_CODE_SESSION_ID': '', 'CHECKLIST_SESSION_ID': ''}), \
             patch.object(sys, 'argv', ['clean_scratch.py', '--preview']), patch('sys.stderr', io.StringIO()):
            with self.assertRaises(SystemExit) as error:
                cleanup.main()
            self.assertEqual(error.exception.code, 2)

    def test_changed_inventory_and_new_process_before_apply_refuse_move(self):
        item = self.item();file = self.write(item, '.build/object')
        original = cleanup.plan
        def changed(*args, **kwargs):
            decision = original(*args, **kwargs)
            file.write_bytes(b'changed while planning')
            return decision
        with patch.object(cleanup, 'plan', side_effect=changed):
            result, records = self.run_cleanup(apply=True)
        self.assertEqual(result, 1);self.assertIn('changed during inspection', records[0]['reason'])
        reader = iter([[], [item / '.build/object']])
        result, records = self.run_cleanup(apply=True, process_reader=lambda: next(reader))
        self.assertEqual(result, 1);self.assertIn('began using', records[0]['reason'])
        self.assertTrue(file.exists());self.assertEqual(list(self.trash.iterdir()), [])

    def test_failed_trash_move_keeps_bytes_and_reports_error(self):
        item = self.item();file = self.write(item, '.build/object')
        def fail(paths, *, staged):
            raise OSError('fixture Trash unavailable')
        result, records = self.run_cleanup(apply=True, mover=fail)
        self.assertEqual(result, 1);self.assertTrue(file.exists())
        self.assertIn('Trash unavailable', records[0]['reason'])

    def test_remaining_files_change_during_move_stops_later_moves(self):
        item = self.item();self.write(item, '.build/object')
        note = self.write(item, 'note', b'unique evidence')
        source = self.write(item, 'src/source.py', b'old source\n')
        def changing_mover(paths, *, staged):
            for path in paths:
                destination = self.trash / path.name;staged.rename(destination)
                note.write_bytes(b'changed concurrently')
                yield path, destination
        with patch.object(cleanup, 'MOVE_BATCH_SIZE', 1):
            result, records = self.run_cleanup(apply=True, mover=changing_mover)
        self.assertEqual(result, 1);self.assertTrue(source.exists())
        self.assertEqual(records[0]['action'], 'trash_move')
        self.assertIn('remaining files changed', records[1]['reason'])

    def test_install_changes_before_first_move_are_retained(self):
        item = self.item();file = self.write(item, '.build/object')
        calls = 0
        def reader():
            nonlocal calls
            calls += 1
            if calls == 2:
                self.installed.write_text(json.dumps({'source_fingerprint': 'b' * 64}))
            return []
        result, records = self.run_cleanup(apply=True, process_reader=reader)
        self.assertEqual(result, 1);self.assertTrue(file.exists())
        self.assertIn('installed round changed', records[0]['reason'])
        self.assertEqual(list(self.trash.iterdir()), [])

    def test_process_starts_between_trash_moves(self):
        item = self.item();self.write(item, '.build/object')
        source = self.write(item, 'src/source.py', b'old source\n')
        self.write(item, 'note', b'private')
        # Observe the new use only after the first path really moved.
        def processes():
            return [item / 'new-process-cwd'] if any(self.trash.iterdir()) else []

        with patch.object(cleanup, 'MOVE_BATCH_SIZE', 1):
            result, records = self.run_cleanup(apply=True, process_reader=processes)
        self.assertEqual(result, 1);self.assertTrue(source.exists())
        self.assertEqual(records[0]['action'], 'trash_move')
        self.assertIn('running process began', records[1]['reason'])

    def test_empty_subdirectories_do_not_fragment_whole_build_or_git_trees(self):
        item = self.item()
        for name in ['.build', 'CompilationCache.noindex', 'module-cache']:
            self.write(item, name + '/deep/tree/object')
            (item / name / 'deep/empty').mkdir()
        self.write(item, 'src/deep/source.py', b'old source\n')
        (item / 'src/empty').mkdir()
        self.write(item, 'unique-note', b'keep')
        # Even empty Git metadata must survive.
        (item / '.git').mkdir()
        expected = {item / name for name in ['.build', 'CompilationCache.noindex', 'module-cache', 'src']}
        self.assertEqual(set(self.plan(item)['moves']), expected)
        result, records = self.run_cleanup(apply=True)
        self.assertEqual(result, 0)
        self.assertEqual({Path(r['source']) for r in records if r['action'] == 'trash_move'}, expected)
        self.assertEqual(len([r for r in records if r['action'] == 'trash_move']), 4)
        self.assertTrue((item / '.git').is_dir())
        self.assertEqual((item / 'unique-note').read_bytes(), b'keep')

    def test_ten_thousand_git_files_move_as_one_folder_with_exact_receipt_bytes(self):
        item = self.item('copy'); note = self.write(item, 'ownership-note', b'private note')
        folder = item / 'store-copies/h1-receipts'
        contents = b'old source\n'
        for i in range(10_000):
            self.write(folder, f'file-{i:05d}', contents)
        (folder / 'empty/nested').mkdir(parents=True)
        # Unmarked scratch keeps unique evidence while coalescing eligible children.
        expected = item / 'store-copies'
        before = cleanup.inventory(item)
        result, preview = self.run_cleanup()
        self.assertEqual(result, 0)
        self.assertEqual(cleanup.inventory(item), before)
        self.assertEqual(preview[0]['eligible_paths'], [str(expected)])
        self.assertEqual(preview[0]['planned_move_count'], 1)
        started = time.monotonic()
        result, records = self.run_cleanup(apply=True)
        elapsed = time.monotonic() - started
        self.assertEqual(result, 0)
        self.assertLess(elapsed, 120, f'10,000-file apply took {elapsed:.2f}s')
        moves = [r for r in records if r['action'] == 'trash_move']
        summary = records[-1]
        size = len(contents) * 10_000
        self.assertEqual(len(moves), 1)
        self.assertEqual(moves[0]['source'], str(expected))
        self.assertEqual(moves[0]['bytes'], size)
        self.assertEqual(moves[0]['journal_state'], 'pending')
        terminal = {key: value for key, value in moves[0].items() if key != 'action'}
        terminal['journal_state'] = 'settled'
        self.assertEqual(summary['destinations'], [terminal])
        self.assertEqual(summary['planned_move_count'], 1)
        self.assertEqual(summary['moved_count'], 1)
        self.assertEqual(summary['moved_bytes'], size)
        self.assertEqual(summary['git_redundant_source_bytes'], size)
        self.assertEqual(summary['kept_bytes'], before[note][3])
        destination = Path(moves[0]['trash'])
        self.assertEqual(destination.parent, self.trash)
        files = [p for p in destination.rglob('*') if p.is_file()]
        self.assertEqual(len(files), 10_000)
        self.assertTrue(all(p.read_bytes() == contents for p in files))
        self.assertTrue((destination / 'h1-receipts/empty/nested').is_dir())
        self.assertTrue(note.exists())
        print(f'CL-291 whole folder: 10,000 Git-redundant files, 1 move, {size} bytes, {elapsed:.3f}s apply')

    def test_mixed_folder_moves_largest_eligible_subtrees_with_exact_counts(self):
        item = self.item('copy')
        folder = item / 'store-copies/h1-receipts'
        for i in range(10_000):
            self.write(folder, f'eligible/deep/file-{i:05d}', b'old source\n')
        self.write(folder, 'mixed/eligible/deep/source.py', b'new source\n')
        loose = self.write(folder, 'mixed/old.py', b'old source\n')
        note = self.write(folder, 'mixed/notes.md', b'unique evidence')
        link = folder / 'retained-link';link.symlink_to(self.repo / 'source.py')
        (folder / 'eligible/empty').mkdir()
        expected = [folder / 'eligible', folder / 'mixed/eligible', loose]
        retained = {p: p.lstat() for p in [note, link]}
        started = time.monotonic()
        result, records = self.run_cleanup(apply=True)
        elapsed = time.monotonic() - started
        self.assertEqual(result, 0)
        self.assertLess(elapsed, 120, f'mixed 10,000-file apply took {elapsed:.2f}s')
        moves = [r for r in records if r['action'] == 'trash_move']
        summary = records[-1]
        sizes = [10_000 * len(b'old source\n'), len(b'new source\n'), len(b'old source\n')]
        self.assertEqual(summary['eligible_paths'], list(map(str, expected)))
        self.assertEqual([r['source'] for r in moves], list(map(str, expected)))
        self.assertEqual([r['bytes'] for r in moves], sizes)
        self.assertEqual(summary['planned_move_count'], 3)
        self.assertEqual(summary['moved_count'], 3)
        self.assertEqual(summary['moved_bytes'], sum(sizes))
        self.assertEqual(summary['git_redundant_source_bytes'], sum(sizes))
        self.assertEqual(summary['kept_bytes'], sum(s.st_size for s in retained.values()))
        for path, metadata in retained.items():
            observed = path.lstat()
            self.assertEqual((observed.st_dev, observed.st_ino, observed.st_mode,
                              observed.st_size, observed.st_mtime_ns, observed.st_ctime_ns),
                             (metadata.st_dev, metadata.st_ino, metadata.st_mode,
                              metadata.st_size, metadata.st_mtime_ns, metadata.st_ctime_ns))
        self.assertEqual(note.read_bytes(), b'unique evidence')
        self.assertEqual(link.readlink(), self.repo / 'source.py')
        for receipt, size in zip(moves, sizes):
            destination = Path(receipt['trash'])
            self.assertEqual(destination.parent, self.trash)
            entries = cleanup.inventory(destination)
            self.assertEqual(sum(e[3] for e in entries.values() if not stat.S_ISDIR(e[2])), size)
        print(f'CL-291 mixed folder: 10,002 Git-redundant files, 3 moves, {sum(sizes)} bytes, {elapsed:.3f}s apply')

    def test_batch_spans_items_and_partly_eligible_folder_keeps_unique_files(self):
        expected = set()
        for i in range(5):
            item = self.item(f'copy-{i}')
            expected.add(self.write(item, 'mixed/old.py', b'old source\n'))
            self.write(item, 'mixed/unique.py', b'unlanded')
            self.write(item, '.build/deep/object')
            expected.add(item / '.build')
        result, records = self.run_cleanup(apply=True)
        self.assertEqual(result, 0)
        self.assertEqual({Path(r['source']) for r in records if r['action'] == 'trash_move'}, expected)
        self.assertEqual(len([r for r in records if r['action'] == 'trashed']), 5)
        self.assertEqual(len([r for r in records if r['action'] == 'trash_move']), 10)
        for item, _ in cleanup.candidates(self.sessions, self.qualification, 'session'):
            self.assertEqual((item / 'mixed/unique.py').read_bytes(), b'unlanded')
            self.assertFalse((item / 'mixed/old.py').exists())

    def test_batch_bounds_count_and_encoded_path_bytes(self):
        entries = [(None, Path('/tmp/' + 'é' * i)) for i in range(1, 9)]
        with patch.object(cleanup, 'MOVE_BATCH_SIZE', 3), patch.object(cleanup, 'MOVE_BATCH_BYTES', 40):
            batches = list(cleanup.move_batches(entries))
        self.assertEqual([entry for batch in batches for entry in batch], entries)
        for batch in batches:
            self.assertLessEqual(len(batch), 3)
            self.assertLessEqual(sum(len(os.fsencode(p)) + 1 for _, p in batch), 40)

    def test_prepared_trash_rename_never_replaces_existing_destination(self):
        item = self.item('source')
        source = self.write(item, 'payload', b'keep original')
        existing = self.trash / ('payload-' + 'f' * 32)
        existing.write_bytes(b'keep destination')
        with patch.dict(os.environ, CHECKLIST_TRASH_DIR=str(self.trash)), \
             patch.object(cleanup.uuid, 'uuid4', return_value=cleanup.uuid.UUID('f' * 32)):
            trash_move = cleanup.ScratchTrash()
            destination = trash_move.prepare(source, cleanup.path_stamp(source))
        with self.assertRaises(FileExistsError):
            trash_move.rename_exclusive(source, destination)
        self.assertEqual(source.read_bytes(), b'keep original')
        self.assertEqual(existing.read_bytes(), b'keep destination')

    def test_prepared_trash_preserves_special_path_names_without_subprocess(self):
        item = self.item('source')
        source = self.write(item, 'quote"and\nnewline.txt', b'payload')
        with patch.dict(os.environ, CHECKLIST_TRASH_DIR=str(self.trash)), \
             patch.object(cleanup.subprocess, 'run', side_effect=AssertionError('Trash subprocess')):
            trash_move = cleanup.ScratchTrash()
            destination = trash_move.prepare(source, cleanup.path_stamp(source))
            trash_move.rename_exclusive(source, destination)
        self.assertFalse(source.exists())
        self.assertEqual(destination.parent, self.trash)
        self.assertEqual(destination.read_bytes(), b'payload')
        self.assertTrue(destination.name.startswith(source.stem + '-'))

    def test_partial_batch_failure_reports_moved_and_unmoved_item_bytes(self):
        first = self.item('a');self.write(first, '.build/object')
        second = self.item('b');self.write(second, '.build/object')
        def partial(paths, *, staged):
            path, = paths
            if path == second:
                raise OSError('partial failure')
            yield path, trash(staged)
        result, records = self.run_cleanup(apply=True, mover=partial)
        self.assertEqual(result, 1)
        self.assertFalse(first.exists());self.assertTrue(second.exists())
        self.assertEqual(len([r for r in records if r['action'] == 'trash_move']), 1)
        errors = [r for r in records if r['action'] == 'kept_error']
        self.assertEqual(len(errors), 1)
        self.assertEqual(errors[0]['path'], str(second))
        self.assertEqual(errors[0]['destinations'], [])
        self.assertEqual(errors[0]['moved_count'], 0)
        self.assertEqual(errors[0]['moved_bytes'], 0)
        self.assertEqual(errors[0]['build_bytes'], len(b'generated'))
        self.assertEqual(next(r for r in records if r.get('path') == str(first))['action'], 'trashed')

    def test_partial_folder_failure_counts_only_confirmed_moves_and_bytes(self):
        item = self.item()
        (item / '.git').mkdir()  # Private-copy layout keeps this unmarked item a single candidate.
        first = self.write(item, 'a/.build/output', b'first build')
        failed = self.write(item, 'b/.build/output', b'failed build')
        last = self.write(item, 'c/source.py', b'old source\n')
        note = self.write(item, 'unique-note', b'retain evidence')
        calls = []
        def partial(paths, *, staged):
            calls.append(list(paths))
            for path in paths:
                if path == item / 'b':
                    raise OSError('fixture folder move failed')
                yield path, trash(staged)
        result, records = self.run_cleanup(apply=True, mover=partial)
        self.assertEqual(result, 1)
        self.assertEqual(calls, [[item / name] for name in ['a', 'b', 'c']])
        moves = [r for r in records if r['action'] == 'trash_move']
        summary = records[-1]
        self.assertEqual([r['bytes'] for r in moves], [len(b'first build'), len(b'old source\n')])
        self.assertEqual(summary['planned_move_count'], 3)
        self.assertEqual(summary['moved_count'], 2)
        self.assertEqual(summary['moved_bytes'], sum(r['bytes'] for r in moves))
        self.assertEqual(summary['build_bytes'], len(b'first buildfailed build'))
        self.assertFalse(first.exists());self.assertFalse(last.exists())
        self.assertEqual(failed.read_bytes(), b'failed build')
        self.assertEqual(note.read_bytes(), b'retain evidence')
        self.assertEqual(len(summary['destinations']), 2)
        self.assertEqual(summary['errors'][0]['source'], str(item / 'b'))

    def test_empty_folder_receipt_has_zero_logical_bytes(self):
        item = self.item()
        (item / 'empty/deep').mkdir(parents=True)
        result, records = self.run_cleanup(apply=True)
        self.assertEqual(result, 0)
        self.assertEqual(records[0]['source'], str(item))
        self.assertEqual(records[0]['bytes'], 0)
        self.assertEqual(records[-1]['planned_move_count'], 1)
        self.assertEqual(records[-1]['moved_count'], 1)
        self.assertEqual(records[-1]['moved_bytes'], 0)

    def test_incomplete_receipts_refuse_success(self):
        item = self.item();self.write(item, '.build/object')
        result, records = self.run_cleanup(apply=True, mover=lambda paths, *, staged: [])
        self.assertEqual(result, 1)
        self.assertIn('receipts incomplete', records[0]['reason'])
        self.assertEqual(records[0]['moved_count'], 0)
        self.assertEqual(records[0]['moved_bytes'], 0)
        self.assertTrue(item.exists())

    def test_released_parent_retires_nested_unmarked_legacy_whole(self):
        root = self.item('review');self.mark(root, release=True)
        nested = root / 'R17C/plan-fixtures/ws1'
        self.write(nested, '.build/object', b'legacy output')
        self.write(root, 'notes.md', b'externally preserved evidence')
        result, records = self.run_cleanup(apply=True)
        self.assertEqual(result, 0)
        self.assertFalse(root.exists())
        summary = next(r for r in records if r.get('path') == str(root))
        self.assertEqual(summary['moved_count'], 1)
        self.assertEqual(summary['released_bytes'], summary['total_bytes'])
        self.assertEqual(summary['retained_legacy_paths'], [str(nested)])

    def test_released_outer_root_does_not_override_valid_nested_unreleased_marker(self):
        root = self.item('review');self.mark(root, release=True)
        nested = root / 'R17C/plan-fixtures/ws1'
        self.write(nested, 'src/source.py', b'old source\n');self.mark(nested)
        self.write(root, '.build/output')
        before = cleanup.inventory(root)
        result, records = self.run_cleanup(apply=True)
        self.assertEqual(result, 0)
        self.assertEqual(cleanup.inventory(root), before)
        self.assertEqual(records[0]['eligible_paths'], [])
        self.assertIn('persistent workspace marker', records[0]['reason'])

    def test_readonly_parent_and_capture_folder_move_across_batches_and_workspaces(self):
        root = self.item('unmarked')
        readonly_parent = root / 'diag1/src'
        first = self.write(root, 'diag1/src/source.py', b'old source\n')
        self.write(root, 'diag1/src/keep.md', b'private evidence')
        capture = self.write(root, '.local/build/capture/source/source.py', b'old source\n').parent
        # Match the original report: a 0555 parent plus a 0555 capture folder
        # itself, with many siblings and a later workspace after the first window.
        self.write(root, '.local/keep.md', b'private evidence')
        self.write(root, '.local/build/keep.md', b'private evidence')
        self.write(root, '.local/build/capture/keep.md', b'private evidence')
        readonly_parent.chmod(0o555);capture.chmod(0o555)
        self.addCleanup(readonly_parent.chmod, 0o755)
        expected = {first, capture}
        for number in range(40):
            item = self.item(f'copy-{number:02d}')
            expected.add(self.write(item, '.build/object').parent)
            self.write(item, 'keep.md', b'private evidence')
        later = self.item('zz-later');expected.add(self.write(later, '.build/object').parent)
        self.write(later, 'keep.md', b'private evidence')
        moved = []
        def mode_checking_mover(paths, *, staged):
            for path in paths:
                self.assertTrue(path.parent.stat().st_mode & stat.S_IWUSR, str(path.parent))
                if staged.is_dir():
                    self.assertTrue(staged.stat().st_mode & stat.S_IWUSR, str(path))
                destination = trash(staged)
                moved.append(path)
                yield path, destination
        with patch.object(cleanup, 'MOVE_BATCH_SIZE', 3):
            result, records = self.run_cleanup(apply=True, mover=mode_checking_mover)
        self.assertEqual(result, 0)
        self.assertEqual(set(moved), expected)
        self.assertEqual(len([r for r in records if r['action'] == 'trash_move']), len(expected))
        self.assertFalse(any(r['action'] == 'kept_error' for r in records))
        self.assertEqual((readonly_parent / 'keep.md').read_bytes(), b'private evidence')
        self.assertEqual(stat.S_IMODE(readonly_parent.stat().st_mode), 0o555)
        # Moved directories retain their original permissions in the Trash.
        moved_capture = next(Path(r['trash']) for r in records
                             if r['action'] == 'trash_move' and r['source'] == str(capture))
        self.assertEqual(stat.S_IMODE(moved_capture.stat().st_mode), 0o555)
        self.addCleanup(moved_capture.chmod, 0o755)

    def test_foreign_released_readonly_copy_never_has_permissions_changed(self):
        foreign = self.item('foreign', session='other-session');self.mark(foreign, session='other-session', release=True)
        protected = foreign  # Whole released root is the permission boundary.
        self.write(foreign, 'keep.md', b'private')
        protected.chmod(0o555)
        self.addCleanup(protected.chmod, 0o755)
        own = self.item('own');owned_output = self.write(own, '.build/object')
        self.write(own, 'keep.md', b'private')
        def enforce_permissions(paths, *, staged):
            for path in paths:
                if path == protected:
                    self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o555)
                    raise PermissionError('foreign read-only directory')
                yield path, trash(staged)
        result, records = self.run_cleanup(apply=True, include_released=True, mover=enforce_permissions)
        self.assertTrue(protected.exists())
        self.assertEqual(stat.S_IMODE(protected.stat().st_mode), 0o555)
        self.assertFalse(owned_output.exists())
        self.assertTrue(any(r.get('path') == str(foreign) and 'reason' in r for r in records))

    def test_failed_move_does_not_block_siblings_later_batches_or_later_workspaces(self):
        expected = set()
        failed = None
        for number in range(40):
            item = self.item(f'copy-{number:02d}')
            path = self.write(item, '.build/object').parent
            self.write(item, 'keep.md', b'private evidence')
            if number == 0:
                failed = path
            else:
                expected.add(path)
        def fail_one(paths, *, staged):
            for path in paths:
                if path == failed:
                    raise PermissionError('fixture permission denied')
                yield path, trash(staged)
        with patch.object(cleanup, 'MOVE_BATCH_SIZE', 3):
            result, records = self.run_cleanup(apply=True, mover=fail_one)
        self.assertEqual(result, 1)
        self.assertTrue(failed.exists())
        receipts = [r for r in records if r['action'] == 'trash_move']
        self.assertEqual({Path(r['source']) for r in receipts}, expected)
        self.assertEqual(len(receipts), len(expected))
        errors = [r for r in records if r['action'] == 'kept_error']
        self.assertEqual(len(errors), 1)
        self.assertEqual(errors[0]['path'], str(failed.parent))
        self.assertIn('permission denied', errors[0]['reason'])

    def test_container_children_have_individual_counts_reasons_and_safety_rules(self):
        container = self.item('w')
        loose = self.write(container, 'brief.md', b'loose private brief')
        loose_git = self.write(container, 'source.py', b'old source\n')
        copies = {}
        for name in ['eligible', 'running', 'recent', 'marked', 'qualified', 'unknown']:
            child = container / name;child.mkdir();copies[name] = child
            self.write(child, 'src/.git/config', b'private git metadata')
            self.write(child, 'src/source.py', b'old source\n')
            self.write(child, '.build/output.o', b'1234')
        self.mark(copies['marked'])
        os.utime(copies['recent'] / '.build/output.o', (self.now - 60, self.now - 60))
        self.write(copies['qualified'], 'capture-manifest.json',
                   json.dumps({'source_fingerprint': self.fingerprint}).encode())
        self.write(copies['unknown'], 'src/unlanded.py', b'uncommitted source')
        process = lambda: [copies['running'] / '.build/output.o']
        before = cleanup.inventory(container)
        result, records = self.run_cleanup(process_reader=process)
        self.assertEqual(result, 0)
        self.assertEqual(cleanup.inventory(container), before)
        summaries = {r['path']: r for r in records if 'build_bytes' in r}
        for child in copies.values():
            self.assertIn(str(child), summaries)
        eligible = summaries[str(copies['eligible'])]
        self.assertEqual(eligible['build_bytes'], 4)
        self.assertEqual(eligible['git_redundant_source_bytes'], len(b'old source\n'))
        self.assertEqual(eligible['kept_bytes'], len(b'private git metadata'))
        self.assertIn('rebuildable build output/cache', eligible['reasons'])
        self.assertIn('exact bytes held by retained Git history', eligible['reasons'])
        for name, reason in [('running', 'running process'), ('recent', 'last 45 minutes'),
                             ('marked', 'persistent workspace marker'), ('qualified', 'latest installed round')]:
            self.assertEqual(summaries[str(copies[name])]['eligible_paths'], [])
            self.assertIn(reason, summaries[str(copies[name])]['reason'])
        result, records = self.run_cleanup(apply=True, process_reader=process)
        self.assertEqual(result, 0)
        for name in ['eligible', 'unknown']:
            self.assertFalse((copies[name] / '.build').exists())
            self.assertFalse((copies[name] / 'src/source.py').exists())
            self.assertTrue((copies[name] / 'src/.git/config').exists())
        self.assertEqual((copies['unknown'] / 'src/unlanded.py').read_bytes(), b'uncommitted source')
        for name in ['running', 'recent', 'marked', 'qualified']:
            self.assertTrue((copies[name] / '.build/output.o').exists())
        self.assertEqual(loose.read_bytes(), b'loose private brief')
        self.assertEqual(loose_git.read_bytes(), b'old source\n')

    def test_marked_container_preserves_all_descendants_and_loose_files(self):
        container = self.item('w');self.mark(container)
        self.write(container, 'copy/src/.git/config', b'git')
        self.write(container, 'copy/src/source.py', b'old source\n')
        self.write(container, 'copy/.build/object')
        self.write(container, 'brief.md', b'private')
        before = cleanup.inventory(container)
        result, records = self.run_cleanup(apply=True)
        self.assertEqual(result, 0)
        self.assertEqual(cleanup.inventory(container), before)
        self.assertFalse(any(r['action'] == 'trash_move' for r in records))

    def test_readonly_parent_with_many_selected_files_is_restored_after_each_batch(self):
        item = self.item();parent = item / 'src'
        self.write(item, 'src/keep.md', b'private')
        expected = {self.write(item, f'src/old-{i}.py', b'old source\n') for i in range(12)}
        parent.chmod(0o555);self.addCleanup(parent.chmod, 0o755)
        def requiring_write(paths, *, staged):
            for path in paths:
                self.assertTrue(path.parent.stat().st_mode & stat.S_IWUSR)
                yield path, trash(staged)
        with patch.object(cleanup, 'MOVE_BATCH_SIZE', 4):
            result, records = self.run_cleanup(apply=True, mover=requiring_write)
        self.assertEqual(result, 0)
        self.assertEqual({Path(r['source']) for r in records if r['action'] == 'trash_move'}, expected)
        self.assertEqual(stat.S_IMODE(parent.stat().st_mode), 0o555)
        self.assertEqual((parent / 'keep.md').read_bytes(), b'private')

    def test_failed_readonly_folder_restores_mode_and_continues_same_item(self):
        item = self.item();failed = self.write(item, '.build/object').parent
        source = self.write(item, 'src/source.py', b'old source\n')
        self.write(item, 'keep.md', b'private')
        failed.chmod(0o555);self.addCleanup(failed.chmod, 0o755)
        def failing_folder(paths, *, staged):
            for path in paths:
                if path == failed:
                    self.assertTrue(staged.stat().st_mode & stat.S_IWUSR)
                    raise PermissionError('one fixture move failed')
                yield path, trash(staged)
        result, records = self.run_cleanup(apply=True, mover=failing_folder)
        self.assertEqual(result, 1)
        self.assertTrue((failed / 'object').exists());self.assertFalse(source.exists())
        self.assertEqual(stat.S_IMODE(failed.stat().st_mode), 0o555)
        summary = next(r for r in records if r['action'] == 'kept_error')
        self.assertEqual(len(summary['errors']), 1)
        self.assertEqual(len(summary['destinations']), 1)

    def test_empty_nested_legacy_folder_is_reported_under_released_root(self):
        item = self.item('review');self.mark(item, release=True)
        legacy = item / 'fixtures/ws1';legacy.mkdir(parents=True)
        output = self.write(item, '.build/object')
        result, records = self.run_cleanup(apply=True)
        self.assertEqual(result, 0);self.assertFalse(output.exists());self.assertFalse(item.exists())
        summary = next(r for r in records if r.get('path') == str(item))
        self.assertEqual(summary['retained_legacy_paths'], [str(legacy)])

    def test_container_root_build_identity_keeps_qualified_or_unreadable_tree(self):
        for name, contents, reason in [
            ('qualified', json.dumps({'source_fingerprint': self.fingerprint}).encode(), 'latest installed round'),
            ('unreadable', b'{', 'unreadable build identity'),
        ]:
            with self.subTest(name=name):
                container = self.item(name)
                self.write(container, 'build-info.json', contents)
                output = self.write(container, 'copy/.build/object')
                result, records = self.run_cleanup(apply=True)
                self.assertEqual(result, 0);self.assertTrue(output.exists())
                summary = next(r for r in records if r.get('path') == str(container))
                self.assertIn(reason, summary['reason']);self.assertEqual(summary['eligible_paths'], [])

    def test_container_recognizes_capture_without_build_or_git_metadata(self):
        container = self.item('w')
        capture = container / 'capture'
        self.write(capture, 'capture-manifest.json', json.dumps({'source_fingerprint': 'b' * 64}).encode())
        source = self.write(capture, 'source/source.py', b'old source\n')
        loose = self.write(container, 'brief.py', b'old source\n')
        result, records = self.run_cleanup(apply=True)
        self.assertEqual(result, 0);self.assertFalse(source.exists());self.assertTrue(loose.exists())
        summary = next(r for r in records if r.get('path') == str(capture))
        self.assertEqual(summary['git_redundant_source_bytes'], len(b'old source\n'))

    def test_discovery_does_not_expand_legacy_or_git_workspace_as_container(self):
        for name in ['ws1', 'git-copy']:
            with self.subTest(name=name):
                item = self.item(name)
                child = item / 'nested-copy';self.write(child, '.build/object')
                self.write(item, 'source.py', b'old source\n')
                if name == 'git-copy':
                    self.write(item, '.git/config', b'private Git metadata')
                result, records = self.run_cleanup()
                self.assertEqual(result, 0)
                summaries = {r['path']: r for r in records if 'build_bytes' in r}
                self.assertIn(str(item), summaries);self.assertNotIn(str(child), summaries)
                if name == 'ws1':
                    self.assertEqual(summaries[str(item)]['eligible_paths'], [])
                    self.assertIn('unmarked legacy persistent workspace', summaries[str(item)]['reason'])
                else:
                    self.assertEqual(summaries[str(item)]['git_redundant_source_bytes'], len(b'old source\n'))

    def test_backend_error_or_extra_receipt_after_last_success_is_not_swallowed(self):
        for name in ['backend', 'duplicate', 'unknown', 'parser']:
            with self.subTest(name=name):
                item = self.item(name);self.write(item, '.build/object')
                def terminal_failure(paths, *, staged):
                    for path in paths:
                        destination = trash(staged)
                        yield path, destination
                    if name == 'backend':
                        raise subprocess.CalledProcessError(5, ['fixture-trash'])
                    if name == 'parser':
                        raise ValueError('fixture unrecognized trailing receipt')
                    yield paths[-1] if name == 'duplicate' else self.root / 'unknown', destination
                result, records = self.run_cleanup(apply=True, mover=terminal_failure)
                self.assertEqual(result, 1)
                self.assertFalse(item.exists())
                self.assertEqual(len([r for r in records if r['action'] == 'trash_move']), 1)
                errors = [r for r in records if r['action'] == 'kept_error']
                self.assertEqual(len(errors), 1)
                self.assertEqual(len(errors[0]['destinations']), 1)

    def test_retry_safety_failure_does_not_relabel_preceding_success(self):
        for failure in ['process', 'installed']:
            with self.subTest(failure=failure):
                # Use a new fixture namespace in each subcase so already kept
                # failures cannot participate in the next subcase's batch.
                session = 'session-' + failure
                items = [self.item(name, session=session) for name in ['a', 'b', 'c']]
                for item in items:
                    self.write(item, '.build/object')
                retry_pending = False
                def reader():
                    nonlocal retry_pending
                    if retry_pending:
                        retry_pending = False
                        if failure == 'process':
                            raise OSError('fixture process inspection failed')
                        self.installed.write_text(json.dumps({'source_fingerprint': 'b' * 64}))
                    return []
                def partial(paths, *, staged):
                    nonlocal retry_pending
                    path, = paths
                    if path == items[1]:
                        retry_pending = True
                        raise PermissionError('fixture second move failed')
                    yield path, trash(staged)
                result, records = self.run_cleanup(apply=True, session_id=session,
                                                   process_reader=reader, mover=partial)
                self.assertEqual(result, 1)
                summaries = {r['path']: r for r in records if 'build_bytes' in r}
                self.assertEqual(summaries[str(items[0])]['action'], 'trashed')
                self.assertEqual(len(summaries[str(items[0])]['destinations']), 1)
                self.assertEqual(summaries[str(items[1])]['action'], 'kept_error')
                self.assertEqual(summaries[str(items[2])]['action'], 'kept_error')
                self.assertIn('process inspection failed' if failure == 'process' else 'installed round changed',
                              summaries[str(items[2])]['reason'])
                self.installed.write_text(json.dumps({'source_fingerprint': self.fingerprint}))

    def test_large_deep_tree_apply_time_bound_and_linear_inspection(self):
        # 250 items, 32,000 small files plus 11 GB logical sparse output. The
        # temporary Trash seam measures traversal/batching without native UI.
        for i in range(250):
            item = self.item(f'copy-{i:03d}')
            for j in range(128):
                self.write(item, f'.build/checkouts/dependency/level-{j % 8}/Sources/file-{j}', b'x')
            (item / '.build/checkouts/dependency/empty').mkdir()
            with (item / '.build/large.o').open('wb') as output:
                output.truncate(44_000_000)
            self.write(item, 'note.md', b'private evidence')
        started = time.monotonic()
        with patch.object(cleanup, 'inventory', wraps=cleanup.inventory) as inspected, \
             patch.object(cleanup, 'running_paths', return_value=[]) as processes:
            result, records = self.run_cleanup(apply=True, process_reader=processes)
        elapsed = time.monotonic() - started
        self.assertEqual(result, 0)
        self.assertLess(elapsed, 60, f'large tree apply took {elapsed:.2f}s')
        self.assertEqual(processes.call_count, 759)  # Planning, 8 group preflights, 3 samples per move.
        # Plan, staged validation, two fresh walks inside the gate, and post-move.
        self.assertEqual(inspected.call_count, 1250)
        summaries = [r for r in records if r['action'] == 'trashed']
        self.assertEqual(len(summaries), 250)
        self.assertEqual(sum(r['build_bytes'] for r in summaries), 11_000_032_000)
        self.assertTrue(all(r['kept_bytes'] == len(b'private evidence') for r in summaries))
        print(f'large-tree fixture: 250 items, 32,000 small files, 11,000,032,000 logical eligible bytes, {elapsed:.3f}s apply')

    def test_main_refuses_symlink_root(self):
        link = self.root / 'linked-sessions';link.symlink_to(self.sessions, target_is_directory=True)
        with patch.object(sys, 'argv', ['clean_scratch.py', '--apply', '--sessions-root', str(link)]), \
             patch('sys.stderr', io.StringIO()):
            with self.assertRaises(SystemExit) as error:
                cleanup.main()
            self.assertEqual(error.exception.code, 2)

    def test_no_permanent_deletion_calls(self):
        tree = ast.parse(Path(cleanup.__file__).read_text())
        calls = [node.func.attr for node in ast.walk(tree) if isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute)]
        for forbidden in ['unlink', 'rmtree', 'remove', 'rmdir', 'removedirs', 'system', 'popen']:
            self.assertNotIn(forbidden, calls)

    def test_cli_requires_explicit_mode_and_uses_overridden_fixture_roots(self):
        for args in [[], ['--preview', '--apply']]:
            with self.subTest(args=args), patch.object(sys, 'argv', ['clean_scratch.py', *args]), redirect_stdout(io.StringIO()), patch('sys.stderr', io.StringIO()):
                with self.assertRaises(SystemExit) as error:
                    cleanup.main()
                self.assertEqual(error.exception.code, 2)
        arguments = ['clean_scratch.py', '--preview', '--session-id', 'session', '--sessions-root', str(self.sessions),
                     '--qualification-root', str(self.qualification), '--repo', str(self.repo),
                     '--installed-info', str(self.installed), '--keep-qualified', str(self.root / 'keep')]
        with patch.object(sys, 'argv', arguments), patch.object(cleanup, 'clean', return_value=0) as runner:
            self.assertEqual(cleanup.main(), 0)
        self.assertEqual(runner.call_args.args[:4], (self.sessions, self.qualification, self.repo, self.installed))
        self.assertEqual(runner.call_args.args[4:], ([self.root / 'keep'], False))
        kwargs = dict(runner.call_args.kwargs)
        # A preview starts background sizes after inspection and plans in a process pool (CL-359 speed).
        self.assertTrue(callable(kwargs.pop('after_inspection')))
        self.assertIs(kwargs.pop('preview_pool'), cleanup.preview_executor)
        self.assertEqual(kwargs, {'session_id': 'session', 'include_released': False,
                                  'owned_qualification': False, 'deadline': None})

    # CL-359: ticket registration, automatic release and size budget.
    def ticket_item(self, name, tickets, files=True):
        item = self.item(name)
        if files:
            self.write(item, 'src/.git/config', b'clone metadata')
            self.write(item, 'notes.md', b'unique work ' + name.encode())
            self.write(item, '.build/output.o', b'1234')
            self.write(item, 'store/checklist.sqlite', b'copied store')
        cleanup.write_marker(item, 'session', 'package workspace', tickets=tickets,
                             ticket_binding=fixture_ticket_binding(tickets))
        return item

    def test_mark_cli_requires_ticket_and_records_sorted_keys(self):
        item = self.item('P1')
        base = self.cli()
        for bad in [['--mark', str(item), '--purpose', 'package'],
                    ['--mark', str(item), '--purpose', 'package', '--ticket', 'cl-1'],
                    ['--preview', '--ticket', 'CL-1']]:
            with self.subTest(bad=bad), patch.object(sys, 'argv', base + bad), \
                 redirect_stdout(io.StringIO()), patch('sys.stderr', io.StringIO()):
                with self.assertRaises(SystemExit) as error:
                    cleanup.main()
                self.assertEqual(error.exception.code, 2)
        self.assertIsNone(cleanup.read_marker(item))
        with patch.object(sys, 'argv', base + ['--mark', str(item), '--purpose', 'package',
                                               '--ticket', 'CL-9', '--ticket', 'CL-10']), redirect_stdout(io.StringIO()):
            self.assertEqual(cleanup.main(), 0)
        self.assertEqual(cleanup.read_marker(item)['tickets'], ['CL-10', 'CL-9'])
        # Re-marking a registered folder may omit --ticket; the registration stays.
        with patch.object(sys, 'argv', base + ['--mark', str(item), '--purpose', 'package again']), redirect_stdout(io.StringIO()):
            self.assertEqual(cleanup.main(), 0)
        self.assertEqual(cleanup.read_marker(item)['tickets'], ['CL-10', 'CL-9'])
        (item / cleanup.WORKSPACE_MARKER).write_text(json.dumps({'version': 1, 'session_id': 'session',
            'purpose': 'x', 'released': False, 'tickets': ['bad key']}))
        with self.assertRaisesRegex(ValueError, 'invalid|ticket keys'):
            cleanup.read_marker(item)

    def test_release_done_releases_only_finished_tickets_and_apply_trashes_whole_folders(self):
        done = self.ticket_item('P-done', ['CL-1'])
        canceled = self.ticket_item('P-canceled', ['CL-1', 'CL-2'])
        mixed = self.ticket_item('P-mixed', ['CL-1', 'CL-3'])
        unknown = self.ticket_item('P-unknown', ['CL-4'])
        running = self.ticket_item('P-running', ['CL-2'])
        untagged = self.item('P-untagged');self.write(untagged, 'notes.md', b'x')
        cleanup.write_marker(untagged, 'session', 'old mark without ticket')
        nested = self.item('container');nested_child = nested / 'P-nested';nested_child.mkdir()
        self.write(nested_child, 'notes.md', b'nested work')
        cleanup.write_marker(nested_child, 'session', 'nested package', tickets=['CL-1'],
                             ticket_binding=fixture_ticket_binding(['CL-1']))
        foreign = self.item('P-foreign', session='other')
        cleanup.write_marker(foreign, 'other', 'other session work', tickets=['CL-1'])
        statuses = {'CL-1': 'done', 'CL-2': 'canceled', 'CL-3': 'active'}
        asked = []
        def reader(keys):
            asked.append(list(keys))
            return {k: statuses[k] for k in keys if k in statuses}
        output = io.StringIO()
        with redirect_stdout(output):
            roots = cleanup.ticket_roots(self.sessions, self.qualification, 'session')
            self.assertEqual(cleanup.release_finished(roots, 'session', reader), 0)
        reports = {Path(r['path']).name: r for r in map(json.loads, output.getvalue().splitlines())}
        self.assertNotIn('P-foreign', reports)
        self.assertEqual({n: r['action'] for n, r in reports.items()},
                         {'P-done': 'released', 'P-canceled': 'released', 'P-mixed': 'kept', 'P-unknown': 'kept',
                          'P-running': 'released', 'P-untagged': 'kept', 'P-nested': 'released'})
        self.assertIn('CL-3', reports['P-mixed']['reason'])
        self.assertIn('no ticket registered', reports['P-untagged']['reason'])
        self.assertFalse(cleanup.read_marker(foreign)['released'])
        self.assertEqual(cleanup.read_marker(done)['released_for_tickets'], ['CL-1'])
        self.assertTrue(cleanup.ticket_released(done))
        result, records = self.run_cleanup(apply=True, process_reader=lambda: [running / '.build/output.o'],
                                           ticket_status_reader=fixture_ticket_status(statuses))
        self.assertEqual(result, 0)
        for path in [done, canceled, nested_child]:
            self.assertFalse(path.exists(), path)
        for path in [mixed, unknown, running, untagged, foreign]:
            self.assertTrue(path.exists(), path)
        by_path = {r['path']: r for r in records if 'ticket_bytes' in r}
        self.assertEqual(by_path[str(done)]['ticket_bytes'], by_path[str(done)]['total_bytes'])
        self.assertEqual(by_path[str(done)]['moved_count'], 1)
        self.assertEqual(by_path[str(running)]['reason'], 'running process uses this item')
        moved = {p.name.rsplit('-', 1)[0]: p for p in self.trash.iterdir()}
        self.assertEqual(sorted(moved), ['P-canceled', 'P-done', 'P-nested'])
        self.assertTrue((moved['P-done'] / 'src/.git/config').exists())
        # Re-marking a released folder makes it persistent again.
        cleanup.write_marker(unknown, 'session', 'reuse', release=True, released_for_tickets=['CL-4'])
        cleanup.write_marker(unknown, 'session', 'reuse', tickets=['CL-5'])
        self.assertNotIn('released_for_tickets', cleanup.read_marker(unknown))
        self.assertFalse(cleanup.ticket_released(unknown))

    def test_session_container_with_own_build_cache_trashes_only_released_workspaces(self):
        container = self.item('p11')
        self.write(container, '.build/CACHEDIR.TAG')
        loose_evidence = self.write(container, 'evidence/hand-in.md', b'uncommitted evidence')
        unmarked_output = self.write(container, 'unmarked-copy/.build/object')
        opened = container / 'open-workspace'
        uncommitted = self.write(opened, 'src/source.py', b'uncommitted work')
        open_build = self.write(opened, '.build/object')
        cleanup.write_marker(opened, 'session', 'open ticket', tickets=['CL-1'])
        released = [container / f'released-{index}' for index in range(3)]
        for index, folder in enumerate(released, start=2):
            self.write(folder, 'src/.git/config')
            keys = [f'CL-{index}']
            cleanup.write_marker(folder, 'session', 'finished ticket', tickets=keys,
                                 ticket_binding=fixture_ticket_binding(keys))
        statuses = {'CL-1': 'active', 'CL-2': 'done', 'CL-3': 'done', 'CL-4': 'canceled'}
        with redirect_stdout(io.StringIO()):
            roots = cleanup.ticket_roots(self.sessions, self.qualification, 'session')
            self.assertEqual(cleanup.release_finished(roots, 'session',
                lambda keys: {key: statuses[key] for key in keys}), 0)
        self.assertFalse(cleanup.read_marker(opened)['released'])
        held = cleanup.inventory(opened)

        result, records = self.run_cleanup()
        self.assertEqual(result, 0)
        by_path = {Path(row['path']): row for row in records}
        self.assertEqual(set(by_path), {opened, *released, unmarked_output.parents[1]})
        self.assertEqual(by_path[opened]['eligible_paths'], [])
        self.assertIn('has not been idle for 7 days', by_path[unmarked_output.parents[1]]['reason'])
        for folder in released:
            self.assertEqual(by_path[folder]['eligible_paths'], [str(folder)])
            self.assertTrue(folder.is_dir())
        self.assertEqual(list(self.trash.iterdir()), [])

        container.chmod(0o555)
        self.addCleanup(container.chmod, 0o755)
        result, records = self.run_cleanup(apply=True, ticket_status_reader=fixture_ticket_status(statuses))
        self.assertEqual(result, 0)
        self.assertEqual(stat.S_IMODE(container.stat().st_mode), 0o555)
        moves = [row for row in records if row['action'] == 'trash_move']
        self.assertEqual([Path(row['source']) for row in moves], released)
        self.assertEqual(set(self.trash.iterdir()), {Path(row['trash']) for row in moves})
        for row in moves:
            self.assertFalse(Path(row['source']).exists())
            self.assertTrue((Path(row['trash']) / 'src/.git/config').is_file())
        self.assertEqual(cleanup.inventory(opened), held)
        self.assertEqual(uncommitted.read_bytes(), b'uncommitted work')
        self.assertEqual(loose_evidence.read_bytes(), b'uncommitted evidence')
        self.assertTrue(open_build.is_file())
        self.assertTrue(unmarked_output.is_file())
        self.assertTrue((container / '.build/CACHEDIR.TAG').is_file())

    def test_build_cache_container_preview_names_each_workspace_hold(self):
        container = self.item('p11')
        self.write(container, '.build/CACHEDIR.TAG')
        assigned, installed, running, invalid, explicit = (
            container / name for name in ['assigned', 'installed', 'running', 'invalid', 'explicit'])
        for folder in (assigned, installed, running, invalid, explicit):
            self.write(folder, 'notes.md')
            self.mark(folder, release=folder != assigned)
        self.write(installed, 'staged-app/build-info.json',
                   json.dumps({'source_fingerprint': self.fingerprint}).encode())
        self.write(invalid, cleanup.WORKSPACE_MARKER, b'{')
        options = {'keep': [explicit], 'process_reader': lambda: [running / 'notes.md']}
        result, records = self.run_cleanup(**options)
        self.assertEqual(result, 0)
        self.assertEqual({row['path']: row['reason'] for row in records}, {
            str(assigned): f'persistent workspace marker; retained: {assigned}',
            str(installed): 'qualified copy of latest installed round (matching source fingerprint)',
            str(running): 'running process uses this item',
            str(invalid): f'invalid/unreadable workspace marker; retained: {invalid}',
            str(explicit): 'explicitly retained qualified copy or persistent build slot',
        })
        self.assertTrue(all(row['eligible_paths'] == [] for row in records))
        self.assertEqual(self.run_cleanup(apply=True, **options)[0], 0)
        self.assertEqual(list(self.trash.iterdir()), [])

    def test_shared_round_receipt_holds_checkout_for_installed_and_previous_fingerprints(self):
        self.installed = self.write(self.root, 'Applications/Checklist.app/Contents/Resources/build-info.json',
                                    json.dumps({'source_fingerprint': self.fingerprint}).encode())
        previous = 'b' * 64
        self.write(self.root, 'Applications/.Checklist-previous-20261127T000000Z-1.app/'
                             'Contents/Resources/build-info.json',
                   json.dumps({'source_fingerprint': previous}).encode())
        for name, fingerprint in [('installed', self.fingerprint), ('previous', previous)]:
            container = self.item(name)
            self.write(container, '.build/CACHEDIR.TAG')
            self.write(container, 'staged/Checklist.app/Contents/Resources/build-info.json',
                       json.dumps({'source_fingerprint': fingerprint}).encode())
            for child in ('round-checkout', 'round-support'):
                workspace = container / child
                self.write(workspace, 'src/source.py')
                self.mark(workspace, release=True)
        for apply in (False, True):
            with self.subTest(apply=apply):
                result, rows = self.run_cleanup(apply=apply)
                self.assertEqual(result, 0)
                self.assertEqual(len(rows), 4)
                self.assertEqual({Path(row['path']).name for row in rows}, {'round-checkout', 'round-support'})
                for row in rows:
                    path = Path(row['path'])
                    self.assertEqual(row['eligible_paths'], [])
                    expected = 'latest installed' if path.parent.name == 'installed' else 'previous installed'
                    self.assertIn(f'qualified copy of {expected} round', row['reason'])
                    self.assertTrue((path / 'src/source.py').is_file())
                self.assertEqual(list(self.trash.iterdir()), [])

    def test_nonmatching_shared_round_receipt_keeps_released_siblings_eligible(self):
        container = self.item('round')
        self.write(container, '.build/CACHEDIR.TAG')
        receipt = self.write(container, 'staged/Checklist.app/Contents/Resources/build-info.json',
                             json.dumps({'source_fingerprint': 'b' * 64}).encode())
        released = [container / name for name in ('checkout', 'support')]
        for workspace in released:
            self.write(workspace, 'src/source.py')
            self.mark(workspace, release=True)
        result, rows = self.run_cleanup()
        self.assertEqual(result, 0)
        self.assertEqual([row['eligible_paths'] for row in rows], [[str(path)] for path in released])
        result, rows = self.run_cleanup(apply=True)
        self.assertEqual(result, 0)
        self.assertEqual([row['source'] for row in rows if row['action'] == 'trash_move'],
                         list(map(str, released)))
        self.assertTrue(receipt.is_file())

    def test_apply_moves_released_workspaces_while_open_sibling_and_loose_logs_change(self):
        for phase in ('before staging', 'during staging', 'during staged observation',
                      'during final workspace check'):
            with self.subTest(phase=phase):
                session = phase.replace(' ', '-')
                container = self.item('round', session=session)
                cache = self.write(container, '.build/cache/object')
                released = [container / name for name in ('retired-a', 'retired-b')]
                for workspace in released:
                    self.write(workspace, 'src/work.py', b'released work')
                    cleanup.write_marker(workspace, session, 'finished work', tickets=['CL-10'],
                                         ticket_binding=fixture_ticket_binding(['CL-10']))
                    cleanup.write_marker(workspace, session, release=True, released_for_tickets=['CL-10'])
                active = container / 'in-progress'
                sibling_receipt = self.write(active, 'src/build-info.json', b'{}')
                cleanup.write_marker(active, session, 'open ticket', tickets=['CL-11'])
                log = self.write(container, 'run-active.jsonl', b'first event\n')
                unrelated = self.write(container, 'reports/last-active.txt', b'previous output')
                writes = []

                def write_activity():
                    log.rename(container / 'run-active-previous.jsonl')
                    log.write_bytes(b'second event\n')
                    self.write(container, 'pid-active', b'1234')
                    unrelated.rename(unrelated.with_name('previous.txt'))
                    self.write(active, 'src/new.py', b'new work in open ticket')
                    sibling_receipt.write_text(json.dumps({'source_fingerprint': self.fingerprint}))
                    writes.append(True)

                stage_source = cleanup.ScratchTrash.stage
                staged = None

                def stage(trash, path):
                    nonlocal staged
                    physical = stage_source(trash, path)
                    if path == released[0]:
                        staged = physical
                        if phase == 'during staging':
                            write_activity()
                    return physical

                def watch_processes():
                    if phase == 'during staged observation' and staged is not None and not writes:
                        write_activity()
                    return [active / 'src']

                compare = cleanup.inventory_stamps_match

                def check_inventory(expected):
                    if (phase == 'during final workspace check' and staged is not None
                            and staged / 'src/work.py' in expected and not writes):
                        write_activity()
                    return compare(expected)

                with patch.object(cleanup.ScratchTrash, 'stage', new=stage), \
                     patch.object(cleanup, 'inventory_stamps_match', new=check_inventory):
                    result, rows = self.run_cleanup(
                        apply=True, session_id=session, process_reader=watch_processes,
                        ticket_status_reader=fixture_ticket_status({'CL-10': 'done'}),
                        after_inspection=write_activity if phase == 'before staging' else None)

                self.assertEqual(writes, [True])
                self.assertEqual((result, [row['reason'] for row in rows if row['action'] == 'kept_error']),
                                 (0, []))
                self.assertEqual([row['source'] for row in rows if row['action'] == 'trash_move'],
                                 list(map(str, released)))
                self.assertTrue(all(not workspace.exists() for workspace in released))
                self.assertFalse(cleanup.read_marker(active)['released'])
                self.assertEqual((active / 'src/new.py').read_bytes(), b'new work in open ticket')
                self.assertEqual(log.read_bytes(), b'second event\n')
                self.assertEqual((container / 'run-active-previous.jsonl').read_bytes(), b'first event\n')
                self.assertTrue(cache.is_file())

    def test_apply_keeps_workspaces_when_shared_cache_changes(self):
        container = self.item('round')
        existing = self.write(container, '.build/cache/old.o')
        workspace = container / 'retired'
        payload = self.write(workspace, 'src/work.py')
        self.mark(workspace, release=True)

        result, rows = self.run_cleanup(
            apply=True, after_inspection=lambda: self.write(existing.parent, 'new.o'))

        self.assertEqual(result, 1)
        held, = rows
        self.assertIn('shared round contents changed', held['reason'])
        self.assertEqual(held['destinations'], [])
        self.assertTrue(payload.is_file())
        self.assertEqual(list(self.trash.iterdir()), [])

    def test_apply_rechecks_new_shared_receipt_after_staged_process_observation(self):
        container = self.item('round')
        self.write(container, '.build/cache/object')
        workspace = container / 'retired'
        payload = self.write(workspace, 'src/work.py')
        self.mark(workspace, release=True)
        receipt = container / 'staged/Checklist.app/Contents/Resources/build-info.json'

        def watch_processes():
            if not workspace.exists():
                self.write(receipt.parent, receipt.name, json.dumps({
                    'source_fingerprint': self.fingerprint,
                }).encode())
            return []

        result, rows = self.run_cleanup(apply=True, process_reader=watch_processes)

        self.assertEqual(result, 1)
        held, = rows
        self.assertIn('shared round contents changed', held['reason'])
        self.assertEqual(held['destinations'], [])
        self.assertTrue(payload.is_file())
        self.assertTrue(receipt.is_file())
        self.assertEqual(list(self.trash.iterdir()), [])

    def assert_late_shared_change_refuses(self, relative_path, data):
        container = self.item('round')
        self.write(container, '.build/cache/old.o')
        self.write(container, 'reports/keep.txt')
        workspace = container / 'retired'
        payload = self.write(workspace, 'src/work.py', b'only copy of retired work')
        self.mark(workspace, release=True)
        written = None
        compare = cleanup.inventory_stamps_match

        def check_inventory(expected):
            nonlocal written
            if written is None and not workspace.exists() and any(
                    isinstance(path, Path) and path.name == payload.name for path in expected):
                written = self.write(container, relative_path, data)
            return compare(expected)

        with patch.object(cleanup, 'inventory_stamps_match', new=check_inventory):
            result, rows = self.run_cleanup(apply=True)

        self.assertEqual(written, container / relative_path)
        self.assertEqual(written.read_bytes(), data)
        self.assertEqual(result, 1)
        held, = rows
        self.assertEqual(held['action'], 'kept_error')
        self.assertIn('shared round contents changed', held['reason'])
        self.assertEqual(held['destinations'], [])
        self.assertEqual(payload.read_bytes(), b'only copy of retired work')
        self.assertEqual(list(self.trash.iterdir()), [])

    def test_new_shared_cache_entry_during_final_workspace_check(self):
        self.assert_late_shared_change_refuses('.build/cache/new.o', b'new shared cache object')

    def test_new_matching_shared_receipt_during_final_workspace_check(self):
        identity = json.dumps({'source_fingerprint': self.fingerprint}).encode()
        self.assert_late_shared_change_refuses('reports/build-info.json', identity)

    def test_new_uppercase_shared_receipt_during_final_workspace_check(self):
        identity = json.dumps({'source_fingerprint': self.fingerprint}).encode()
        self.assert_late_shared_change_refuses('reports/BUILD-INFO.JSON', identity)

    shared_walk_files = ('.build/cache/deep/old.o', 'module-cache/deep/old.o',
                         'reports/nested/keep.txt')

    def assert_final_shared_walk_change(self, directory, change, *, during_descent=False):
        session = 'walk-' + directory.replace('/', '-') + '-' + change
        container = self.item('round', session=session)
        for relative in self.shared_walk_files:
            self.write(container, relative)
        cache = container / '.build/cache/deep'
        log = self.write(container, 'run-active.jsonl')
        workspace, sibling = container / 'retired', container / 'active'
        payload = self.write(workspace, 'src/work.py', b'only copy of retired work')
        self.mark(workspace, session=session, release=True)
        self.write(sibling, 'src/old.py')
        self.mark(sibling, session=session)

        trash_before = set(self.trash.iterdir())
        listed = container / directory
        in_cache = any(part in cleanup.BUILD_NAMES for part in Path(directory).parts)
        final_inventory_checked = False
        writes = []
        samples_after_write = []
        compare, scan, stamp = cleanup.inventory_stamps_match, os.scandir, cleanup.path_stamp

        identity = json.dumps({'source_fingerprint': self.fingerprint}).encode()
        incoming_contents = {
            'receipt-tree': ('Checklist.app/Contents/Resources/build-info.json', identity),
            'cache-tree': ('module-cache/new.o', b'new shared cache'),
            'nested-tree': ('ordinary/deeper/build-info.json', identity),
        }
        incoming = self.root / 'incoming' / session
        if change in incoming_contents:
            relative, data = incoming_contents[change]
            self.write(incoming, relative, data)
        elif change == 'directory-link':
            self.write(incoming, 'build-info.json', identity)

        def publish():
            if change == 'unrelated':
                log.rename(container / 'run-active-previous.jsonl')
                writes.append(self.write(container, log.name))
                writes.append(self.write(sibling, 'src/new.py'))
                if not in_cache:
                    writes.append(self.write(listed, 'unrelated.txt'))
                return

            published = listed / 'stage-output'
            if change == 'receipt':
                published = self.write(listed, 'build-info.json', identity)
            elif change == 'cache':
                published = self.write(listed, 'CompilationCache/new.o').parent
            elif change == 'empty-directory':
                published.mkdir()
            elif change == 'directory-link':
                published.symlink_to(incoming, target_is_directory=True)
            elif change == 'removed-directory':
                published = self.root / 'parked-directory'
                listed.rename(published)
            else:
                incoming.rename(published)
            writes.append(published)

        def check_inventory(expected):
            nonlocal final_inventory_checked
            result = compare(expected)
            if not workspace.exists() and any(
                    isinstance(path, Path) and path.name == payload.name for path in expected):
                final_inventory_checked = True
            return result

        @contextmanager
        def check_listing(path):
            if (final_inventory_checked and not during_descent and not writes
                    and not isinstance(path, int) and Path(path) == listed):
                with scan(path) as entries:
                    before = list(entries)
                publish()
                yield iter(before)
            else:
                with scan(path) as entries:
                    yield entries

        def check_stamp(path, **options):
            if final_inventory_checked and during_descent and not writes and Path(path) == cache:
                publish()
            return stamp(path, **options)

        def observe_processes():
            if writes:
                samples_after_write.append(True)
            return [sibling / 'src']

        with patch.object(cleanup, 'inventory_stamps_match', new=check_inventory), \
             patch.object(os, 'scandir', new=check_listing), \
             patch.object(cleanup, 'path_stamp', new=check_stamp):
            result, rows = self.run_cleanup(apply=True, session_id=session, process_reader=observe_processes)

        self.assertTrue(writes)
        self.assertTrue(all(path.exists() for path in writes))
        if change == 'directory-link':
            self.assertTrue(writes[0].is_symlink())
        moves = [row for row in rows if row['action'] == 'trash_move']
        if change in {'unrelated', 'removed-directory'}:
            self.assertEqual((result, samples_after_write), (0, [True]))
            move, = moves
            self.assertEqual(move['source'], str(workspace))
            self.assertFalse(workspace.exists())
            self.assertEqual((Path(move['trash']) / 'src/work.py').read_bytes(), b'only copy of retired work')
        else:
            self.assertEqual((result, moves, samples_after_write), (1, [], []))
            kept = next(row for row in rows if row.get('path') == str(workspace))
            self.assertEqual(kept['action'], 'kept_error')
            self.assertIn('shared round contents changed', kept['reason'])
            self.assertEqual(payload.read_bytes(), b'only copy of retired work')
            self.assertEqual(set(self.trash.iterdir()), trash_before)

    def test_relevant_arrivals_after_each_final_shared_listing(self):
        directories = sorted({str(parent) for name in self.shared_walk_files for parent in Path(name).parents})
        changes = ('receipt', 'cache', 'empty-directory', 'receipt-tree', 'cache-tree', 'nested-tree',
                   'directory-link', 'unrelated')
        for directory in directories:
            for change in changes:
                with self.subTest(directory=directory, change=change):
                    self.assert_final_shared_walk_change(directory, change)

    def test_root_receipt_published_during_final_shared_walk_stops_move(self):
        self.assert_final_shared_walk_change('.', 'receipt', during_descent=True)

    def test_root_cache_created_during_final_shared_walk_stops_move(self):
        self.assert_final_shared_walk_change('.', 'cache', during_descent=True)

    def test_matching_receipt_inside_newly_published_stage_directory(self):
        self.assert_final_shared_walk_change('.', 'receipt-tree', during_descent=True)

    def test_shared_cache_inside_newly_published_stage_directory(self):
        self.assert_final_shared_walk_change('.', 'cache-tree', during_descent=True)

    def test_removing_ordinary_directory_without_shared_dependencies_allows_move(self):
        self.assert_final_shared_walk_change('reports/nested', 'removed-directory')

    def test_replacement_before_closing_listing_holds_workspace(self):
        original = json.dumps({'source_fingerprint': 'b' * 64}).encode()
        matching = json.dumps({'source_fingerprint': self.fingerprint}).encode()
        for session, data in [('matching-identity', matching), ('same-bytes', original)]:
            with self.subTest(session=session):
                container = self.item('round', session=session)
                self.write(container, '.build/cache/old.o')
                workspace = container / 'retired'
                payload = self.write(workspace, 'src/work.py', b'unique released work')
                self.mark(workspace, session=session, release=True)
                receipt = self.write(container, 'reports/staged/build-info.json', original)
                incoming = self.write(self.root, session + '-incoming.json', data)
                old_receipt = self.root / (session + '-previous.json')
                scan, stamp, compare = os.scandir, cleanup.path_stamp, cleanup.inventory_stamps_match
                workspace_checked = published = False
                closing_reads, late_process_samples = [], []

                def replace_after_stamp(path, **options):
                    nonlocal published
                    observed = stamp(path, **options)
                    if Path(path) == receipt and not published:
                        receipt.rename(old_receipt)
                        incoming.rename(receipt)
                        published = True
                    return observed

                def check_inventory(expected):
                    nonlocal workspace_checked
                    if workspace_checked and not published and any(Path(path) == receipt for path in expected):
                        with patch.object(cleanup, 'path_stamp', new=replace_after_stamp):
                            return compare(expected)
                    result = compare(expected)
                    if not workspace.exists() and any(
                            isinstance(path, Path) and path.name == payload.name for path in expected):
                        workspace_checked = True
                    return result

                def list_directory(path):
                    if published and Path(path) == receipt.parent:
                        closing_reads.append(path)
                    return scan(path)

                def observe_processes():
                    if published:
                        late_process_samples.append(True)
                    return []

                with patch.object(cleanup, 'inventory_stamps_match', new=check_inventory), \
                     patch.object(os, 'scandir', new=list_directory):
                    result, rows = self.run_cleanup(apply=True, session_id=session, process_reader=observe_processes)

                self.assertTrue(published)
                self.assertTrue(closing_reads)
                self.assertEqual(late_process_samples, [])
                self.assertEqual(receipt.read_bytes(), data)
                self.assertNotEqual(receipt.stat().st_ino, old_receipt.stat().st_ino)
                self.assertEqual(result, 1)
                self.assertFalse(any(row['action'] == 'trash_move' for row in rows))
                self.assertEqual(payload.read_bytes(), b'unique released work')

    def test_former_open_sibling_becomes_shared_directory_before_pre_stage_scan(self):
        container = self.item('round')
        self.write(container, '.build/cache/object')
        workspace, sibling = container / 'retired', container / 'open'
        payload = self.write(workspace, 'src/work.py', b'released workspace data')
        self.mark(workspace, release=True)
        self.write(sibling, 'src/work.py', b'open ticket data')
        self.mark(sibling)
        incoming = self.root / 'incoming'
        receipt = 'stage/Checklist.app/Contents/Resources/build-info.json'
        identity = json.dumps({'source_fingerprint': self.fingerprint}).encode()
        self.write(incoming, receipt, identity)

        def publish():
            sibling.rename(self.root / 'previous-open')
            incoming.rename(sibling)

        status, rows = self.run_cleanup(apply=True, after_inspection=publish)

        self.assertEqual(status, 1)
        self.assertEqual((sibling / receipt).read_bytes(), identity)
        self.assertEqual(payload.read_bytes(), b'released workspace data')
        self.assertFalse(any(row['action'] == 'trash_move' for row in rows))
        self.assertEqual(list(self.trash.iterdir()), [])

    def test_original_name_reappears_as_shared_directory_before_final_scan(self):
        container = self.item('round')
        self.write(container, '.build/cache/object')
        workspace = container / 'retired'
        self.write(workspace, 'src/work.py', b'released workspace data')
        self.mark(workspace, release=True)
        incoming = self.root / 'incoming'
        receipt = 'stage/Checklist.app/Contents/Resources/build-info.json'
        identity = json.dumps({'source_fingerprint': self.fingerprint}).encode()
        self.write(incoming, receipt, identity)
        compare = cleanup.inventory_stamps_match
        staged_payload = None

        def publish_during_inventory(expected):
            nonlocal staged_payload
            if staged_payload is None and not workspace.exists():
                for path in expected:
                    if isinstance(path, Path) and path.name == 'work.py':
                        staged_payload = path
                        incoming.rename(workspace)
                        break
            return compare(expected)

        with patch.object(cleanup, 'inventory_stamps_match', new=publish_during_inventory):
            status, rows = self.run_cleanup(apply=True)

        self.assertEqual(status, 1)
        self.assertIsNotNone(staged_payload)
        held = next(row for row in rows if row.get('path') == str(workspace))
        self.assertEqual(held['staged_path'], str(staged_payload.parent.parent))
        self.assertIn('original name occupied', held['reason'])
        self.assertEqual(staged_payload.read_bytes(), b'released workspace data')
        self.assertEqual((workspace / receipt).read_bytes(), identity)
        self.assertFalse(any(row['action'] == 'trash_move' for row in rows))
        self.assertEqual(list(self.trash.iterdir()), [])

    def test_loose_scratch_file_is_retained_with_a_file_reason(self):
        workspace = self.item()
        loose = self.write(workspace.parent, 'run.jsonl', b'uncommitted log')
        for apply in (False, True):
            with self.subTest(apply=apply):
                result, rows = self.run_cleanup(apply=apply)
                row = next(row for row in rows if row.get('path') == str(loose))
                self.assertEqual((result, row['reason']), (0, 'loose file at scratch root; retained'))
                self.assertEqual(row['eligible_paths'], [])
                self.assertEqual(row['kept_bytes'], len(b'uncommitted log'))
                self.assertEqual(loose.read_bytes(), b'uncommitted log')

    def test_apply_rechecks_shared_round_receipt_before_trashing_checkout(self):
        container = self.item('round')
        self.write(container, '.build/CACHEDIR.TAG')
        workspace = container / 'checkout'
        payload = self.write(workspace, 'src/source.py')
        self.mark(workspace, release=True)
        observations = 0

        def process_reader():
            nonlocal observations
            observations += 1
            if observations == 2:
                self.write(container, 'staged/Checklist.app/Contents/Resources/build-info.json',
                           json.dumps({'source_fingerprint': self.fingerprint}).encode())
            return []

        result, rows = self.run_cleanup(apply=True, process_reader=process_reader)
        self.assertEqual(result, 1)
        self.assertEqual(len(rows), 1)
        self.assertEqual(rows[0]['action'], 'kept_error')
        self.assertIn('qualified copy of latest installed round', rows[0]['reason'])
        self.assertTrue(payload.is_file())
        self.assertEqual(list(self.trash.iterdir()), [])

    def test_apply_rechecks_process_use_after_shared_round_scan(self):
        container = self.item('round')
        self.write(container, '.build/CACHEDIR.TAG')
        checkout = container / 'checkout'
        payload = self.write(checkout, 'src/work.py', b'workspace payload')
        sibling = container / 'idle'
        self.write(sibling, 'src/work.py')
        for workspace in (checkout, sibling):
            self.mark(workspace, release=True)

        original = cleanup.shared_round_receipts
        scans = []
        observed_paths = []
        def scan(root, workspaces, receipt_bytes):
            scans.append(set(workspaces))
            if len(scans) == 2:
                observed_paths.append(payload)
            yield from original(root, workspaces, receipt_bytes)

        with patch.object(cleanup, 'shared_round_receipts', side_effect=scan):
            result, rows = self.run_cleanup(apply=True, process_reader=lambda: list(observed_paths))
        self.assertEqual(result, 1)
        self.assertEqual(len(scans), 5)
        names = {str(checkout), str(sibling)}
        self.assertEqual(scans[:3], [names] * 3)  # Planning and both pre-stage scans.
        staged, = scans[-1] - names
        self.assertEqual(scans[3:], [names | {staged}] * 2)  # Both staged scans.
        self.assertTrue(Path(staged).name.startswith('.idle.checklist-retiring-'))
        self.assertEqual([row['source'] for row in rows if row['action'] == 'trash_move'],
                         [str(sibling)])
        decision = next(row for row in rows if row.get('path') == str(checkout))
        self.assertIn('running process began', decision['reason'])
        self.assertEqual(decision['moved_count'], 0)
        self.assertEqual(payload.read_bytes(), b'workspace payload')
        self.assertTrue(checkout.is_dir())

    def test_apply_rechecks_child_marker_after_shared_round_scan(self):
        container = self.item('round')
        self.write(container, '.build/CACHEDIR.TAG')
        workspace = container / 'checkout'
        payload = self.write(workspace, 'src/source.py')
        self.mark(workspace, release=True)
        original = cleanup.shared_round_receipts
        scans = 0

        def scan(root, workspaces, receipt_bytes):
            nonlocal scans
            yield from original(root, workspaces, receipt_bytes)
            scans += 1
            if scans == 2:
                self.mark(workspace)  # Reassign while the shared tree is inspected.

        with patch.object(cleanup, 'shared_round_receipts', side_effect=scan):
            result, rows = self.run_cleanup(apply=True)
        self.assertEqual(result, 1)
        self.assertEqual(scans, 2)
        self.assertEqual(len(rows), 1)
        self.assertEqual(rows[0]['reason'], 'workspace ownership/release changed; stopped')
        self.assertTrue(payload.is_file())
        self.assertFalse(cleanup.read_marker(workspace)['released'])
        self.assertEqual(list(self.trash.iterdir()), [])

    def test_apply_refuses_injected_changes_after_slow_observations(self):
        change_cases = {
            're-marked persistent': 'workspace ownership/release changed; stopped',
            'release withdrawn': 'workspace ownership/release changed; stopped',
            'installed matches receipt': 'installed round changed; rerun preview with its qualified copy retained',
            'rollback matches receipt': 'installed round changed; rerun preview with its qualified copy retained',
            'new process': 'running process began using item; stopped',
            'new inventory file': 'item changed during inspection/Trash moves; stopped',
            'new explicit keep': 'explicitly retained qualified copy or persistent build slot',
            'shared receipt matches installed': 'qualified copy of latest installed round (matching source fingerprint); stopped before Trash',
        }
        round_wide = {'re-marked persistent', 'release withdrawn', 'installed matches receipt',
                      'rollback matches receipt', 'shared receipt matches installed'}
        between_moves = {'after rename', 'after receipt output'}
        stages = ('shared scan', 'process refresh', 'size walk', 'after rename', 'after receipt output',
                  'final metadata')
        for stage_index, stage in enumerate(stages):
            for case_index, (case, expected_reason) in enumerate(change_cases.items()):
                with self.subTest(stage=stage, change=case):
                    session = f'fixture-{stage_index}-{case_index}'
                    container = self.item('round', session=session)
                    self.write(container, '.build/CACHEDIR.TAG')
                    checkout = container / 'checkout'
                    sibling = container / 'idle'
                    payload = self.write(checkout, 'src/work.py', b'original payload')
                    self.write(sibling, 'src/work.py')
                    first = container / 'a-earlier'
                    workspaces = [checkout, sibling]
                    if stage in between_moves:
                        self.write(first, 'src/work.py', b'first move')
                        workspaces.insert(0, first)
                    for workspace in workspaces:
                        self.mark(workspace, session=session, release=True)
                    identity = lambda value: json.dumps({'source_fingerprint': value}).encode()
                    next_build = 'b' * 64
                    receipt = self.write(container, 'staged/Checklist.app/Contents/Resources/build-info.json',
                                         identity(next_build))
                    applications = self.root / f'Applications-{stage_index}-{case_index}'
                    self.installed = self.write(applications, 'Checklist.app/Contents/Resources/build-info.json',
                                                identity(self.fingerprint))
                    def switch_installed():
                        self.installed.write_bytes(identity(next_build))

                    if stage == 'process refresh' and case == 'installed matches receipt':
                        installed_target = self.installed.with_name('installed-target.json')
                        self.installed.rename(installed_target)
                        link = self.installed.with_name('receipt-link.json')
                        link.symlink_to(installed_target)
                        self.installed.symlink_to(link)
                        new_target = self.write(installed_target.parent, 'new-build.json', identity(next_build))

                        def switch_installed():
                            moved_link = link.with_name('old-receipt-link.json')
                            link.rename(moved_link)
                            link.symlink_to(new_target)
                    self.write(applications, '.Checklist-previous-20261127T000000Z-1.app/'
                                             'Contents/Resources/build-info.json', identity('c' * 64))
                    processes, keeps, injected = [], [], []
                    changed_receipt = receipt
                    if stage == 'after rename':
                        # The old workspace name is no longer a discovery boundary.
                        changed_receipt = first / 'source-manifest.json'
                    elif stage == 'after receipt output':
                        changed_receipt = container / 'source-manifest.json'
                    changes = {
                        're-marked persistent': lambda: cleanup.write_marker(
                            checkout, session, 'opened another ticket', tickets=['CL-21']),
                        'release withdrawn': lambda: (checkout / cleanup.WORKSPACE_MARKER).rename(
                            self.root / f'withdrawn-{session}.json'),
                        'installed matches receipt': switch_installed,
                        'rollback matches receipt': lambda: self.write(
                            applications, '.Checklist-previous-20261127T000001Z-2.app/'
                                          'Contents/Resources/build-info.json', identity(next_build)),
                        'new process': lambda: processes.append(payload),
                        'new inventory file': lambda: self.write(checkout, 'src/new.py', b'new source'),
                        'new explicit keep': lambda: keeps.append(checkout),
                        'shared receipt matches installed': lambda: self.write(
                            changed_receipt.parent, changed_receipt.name, identity(self.fingerprint)),
                    }

                    def inject(point):
                        if point == stage:
                            changes[case]()
                            injected.append(point)

                    scans, reads = 0, 0
                    scan_receipts, size_reader = cleanup.shared_round_receipts, cleanup.du_sizes
                    read_stamp = cleanup.path_stamp

                    def during_metadata(path, *, follow_symlinks=False):
                        # The released checkout's payload is inspected here
                        # during the final inventory pass, after planning.
                        if path == payload and not injected:
                            inject('final metadata')
                        return read_stamp(path, follow_symlinks=follow_symlinks)

                    def scan(root, workspaces, receipt_bytes):
                        nonlocal scans
                        scans += 1
                        if scans == 2:
                            inject('shared scan')
                        yield from scan_receipts(root, workspaces, receipt_bytes)

                    def process_reader():
                        nonlocal reads
                        reads += 1
                        if reads == 3:
                            inject('process refresh')
                        return list(processes)

                    def size_walk(paths):
                        inject('size walk')
                        return size_reader(paths)

                    account_for_move, record_receipt = cleanup.note_directory_changes, cleanup.record_move

                    def after_rename(expected, shared, directories):
                        if container in directories and stage == 'after rename' and not injected:
                            self.assertFalse(first.exists())
                            self.assertTrue(checkout.exists())
                            inject('after rename')
                        account_for_move(expected, shared, directories)

                    def after_receipt(decision, path, destination, timings, unsynced=False):
                        record_receipt(decision, path, destination, timings, unsynced)
                        if path == first and stage == 'after receipt output':
                            self.assertFalse(first.exists())
                            self.assertTrue(checkout.exists())
                            inject('after receipt output')

                    with patch.object(cleanup, 'shared_round_receipts', side_effect=scan), \
                         patch.object(cleanup, 'du_sizes', side_effect=size_walk), \
                         patch.object(cleanup, 'path_stamp', side_effect=during_metadata), \
                         patch.object(cleanup, 'note_directory_changes', side_effect=after_rename), \
                         patch.object(cleanup, 'record_move', side_effect=after_receipt):
                        code, rows = self.run_cleanup(
                            apply=True, session_id=session, keep=keeps, process_reader=process_reader,
                            after_inspection=lambda: cleanup.du_sizes([container]))
                    self.assertEqual(injected, [stage])
                    self.assertEqual(code, 1)
                    by_path = {row['path']: row for row in rows if 'path' in row}
                    held = by_path[str(checkout)]
                    self.assertEqual(held['action'], 'kept_error')
                    reason = expected_reason
                    if (case == 'shared receipt matches installed'
                            and stage in {'process refresh', 'final metadata'}):
                        reason = 'shared round contents changed during inspection; stopped'
                    self.assertEqual(held['reason'], reason)
                    self.assertEqual(held['moved_count'], 0)
                    self.assertEqual(held['destinations'], [])
                    self.assertEqual(payload.read_bytes(), b'original payload')
                    expected_moves = [str(first)] if stage in between_moves else []
                    if case not in round_wide:
                        expected_moves.append(str(sibling))
                    self.assertEqual([row['source'] for row in rows if row['action'] == 'trash_move'],
                                     expected_moves)
                    self.assertEqual(sibling.is_dir(), case in round_wide)

    def test_fingerprinted_qualification_marker_is_published_under_lock(self):
        root = self.item(qualification=True)
        write = cleanup.write_marker

        def checked_write(*args, **kwargs):
            with self.assertRaisesRegex(publication.PublicationBusy, 'qualification marker'):
                with publication.publication_lock('fixture contender', timeout=0):
                    self.fail('publication lock was free during qualification')
            return write(*args, **kwargs)

        with patch.object(cleanup, 'write_marker', side_effect=checked_write):
            cleanup.mark_qualification(root, self.fingerprint, 'fixture qualification')
        with publication.publication_lock('fixture after marker', timeout=0):
            self.assertEqual(cleanup.read_marker(root)['source_fingerprint'], self.fingerprint)

    def test_apply_refuses_at_publication_wait_bound_before_planning(self):
        workspace = self.item()
        self.write(workspace, '.build/object')
        argv = ['clean_scratch.py', '--apply', '--sessions-root', str(self.sessions),
                '--qualification-root', str(self.qualification), '--repo', str(self.repo),
                '--installed-info', str(self.installed)]
        output = io.StringIO()
        with publication.publication_lock('fixture publisher'):
            preview_code, preview = self.run_cleanup()
            self.assertEqual(preview_code, 0)
            self.assertEqual(preview[0]['eligible_paths'], [str(workspace)])
            started = time.monotonic()
            with patch.object(sys, 'argv', argv), redirect_stdout(output), \
                 patch.object(cleanup, 'plan', side_effect=AssertionError('planned under publisher')), \
                 patch.object(cleanup, 'storage_report', side_effect=AssertionError('sized after refusal')):
                code = cleanup.main()
            elapsed = time.monotonic() - started
        self.assertEqual(code, 1)
        held = json.loads(output.getvalue())
        self.assertEqual(held['action'], 'kept_error')
        self.assertIn('busy after 2 s', held['reason'])
        self.assertIn(f'fixture publisher (PID {os.getpid()})', held['reason'])
        self.assertGreaterEqual(elapsed, publication.SCRATCH_WAIT_SECONDS)
        self.assertLess(elapsed, publication.SCRATCH_WAIT_SECONDS + 5)
        self.assertTrue(workspace.exists())
        self.assertEqual(list(self.trash.iterdir()), [])
        print(f'publication contention refused scratch apply in {elapsed:.3f} s')
        with publication.publication_lock('fixture retry', timeout=0):
            pass

    def test_v524k_publications_wait_at_final_checks_then_protect_workspace(self):
        for change in ('installed', 'rollback', 'shared receipt'):
            with self.subTest(change=change):
                session = 'late-' + change.replace(' ', '-')
                parent = self.item('round', session=session)
                self.write(parent, '.build/CACHEDIR.TAG')
                checkout = parent / 'checkout'
                payload = self.write(checkout, 'src/work.py', b'unique workspace')
                self.mark(checkout, session=session, release=True)
                other = 'b' * 64
                def identity(fingerprint):
                    return json.dumps({'source_fingerprint': fingerprint}).encode()
                receipt = self.write(parent, 'staged/deep/build-info.json', identity(other))
                apps = self.root / session
                self.installed = self.write(apps, 'Checklist.app/Contents/Resources/build-info.json',
                                            identity(self.fingerprint))
                previous = self.write(apps, '.Checklist-previous-20261128T000000Z-1.app/'
                                      'Contents/Resources/build-info.json', identity('c' * 64))
                publications = {
                    'installed': (self.installed, other),
                    'rollback': (previous, other),
                    'shared receipt': (receipt, self.fingerprint),
                }
                file, match = publications[change]
                initial_stamp = file.stat()
                original_bytes = file.read_bytes()
                begin, waiting, published = Event(), Event(), Event()

                def publish():
                    if not begin.wait(15):
                        raise AssertionError('did not reach the V524k publication point')
                    try:
                        with publication.publication_lock(change, timeout=0):
                            raise AssertionError('publisher entered the final Trash interval')
                    except publication.PublicationBusy:
                        waiting.set()
                    with publication.publication_lock(change, timeout=15):
                        file.write_bytes(identity(match))
                        published.set()

                def inject():
                    begin.set()
                    self.assertTrue(waiting.wait(15), 'publisher did not contend for the lock')
                    self.assertEqual(file.read_bytes(), original_bytes)
                    self.assertFalse(published.is_set())

                check_file = cleanup.validate_staged_file
                check_round = cleanup.confirm_staged_round
                read_stamp = cleanup.path_stamp
                round_checks = 0
                receipt_checks = 0

                def file_check(decision, source, staged):
                    if change != 'shared receipt':
                        # The final installed/rollback observation has returned.
                        inject()
                    check_file(decision, source, staged)

                def stamp(path, **options):
                    nonlocal receipt_checks
                    sampled = read_stamp(path, **options)
                    if change == 'shared receipt' and Path(path) == receipt:
                        receipt_checks += 1
                        if receipt_checks == 2:
                            # The final receipt bytes and the file stamp were read.
                            inject()
                    return sampled

                def round_check(*args):
                    nonlocal round_checks
                    round_checks += 1
                    if round_checks == 2:
                        with patch.object(cleanup, 'path_stamp', side_effect=stamp):
                            check_round(*args)
                    else:
                        check_round(*args)

                def stop_at_trash(paths, *, staged):
                    self.assertEqual(paths, [checkout])
                    self.assertEqual((staged / 'src/work.py').read_bytes(), b'unique workspace')
                    self.assertFalse(published.is_set())
                    self.assertEqual(file.read_bytes(), original_bytes)
                    raise OSError('fixture paused before Trash')

                with ThreadPoolExecutor(max_workers=1) as workers:
                    publisher = workers.submit(publish)
                    with patch.object(cleanup, 'validate_staged_file', side_effect=file_check), \
                         patch.object(cleanup, 'confirm_staged_round', side_effect=round_check):
                        code, rows = self.run_cleanup(apply=True, session_id=session, mover=stop_at_trash)
                    publisher.result(timeout=20)

                self.assertEqual(code, 1)
                self.assertIn('fixture paused before Trash', rows[0]['reason'])
                self.assertTrue(published.is_set())
                self.assertEqual(file.stat().st_ino, initial_stamp.st_ino)
                self.assertEqual(file.read_bytes(), identity(match))
                code, rows = self.run_cleanup(apply=True, session_id=session)
                self.assertEqual(code, 0)
                held, = rows
                expected = 'previous' if change == 'rollback' else 'latest'
                self.assertIn(f'qualified copy of {expected} installed round', held['reason'])
                self.assertEqual(held['eligible_paths'], [])
                self.assertEqual(payload.read_bytes(), b'unique workspace')
                self.assertEqual(list(self.trash.iterdir()), [])

    def test_two_phase_move_rejects_changes_across_staging_boundaries(self):
        changes = (
            'persistent marker', 'withdrawn release', 'installed fingerprint', 'rollback fingerprint',
            'process', 'new nested work', 'new nested marker', 'keep', 'shared receipt replacement',
            'shared receipt in-place installed', 'shared receipt in-place nonmatching', 'same-size work edit',
        )
        round_wide = set(changes[:4]) | set(changes[8:11])
        phases = ('before stage', 'after stage', 'during validation', 'before commit')
        identity = lambda fingerprint, note='before': json.dumps(
            {'source_fingerprint': fingerprint, 'note': note}).encode()
        staged_fingerprint = 'b' * 64
        for phase in phases:
            for case in changes:
                with self.subTest(phase=phase, case=case):
                    session = f'staged-{phases.index(phase)}-{changes.index(case)}'
                    container = self.item('round', session=session)
                    self.write(container, '.build/CACHEDIR.TAG')
                    checkout, sibling = container / 'checkout', container / 'idle'
                    self.write(checkout, 'src/nested/work.py', b'old')
                    self.write(sibling, 'src/work.py')
                    for folder in (checkout, sibling):
                        self.mark(folder, session=session, release=True)
                    receipt = self.write(container, 'staged/deep/build-info.json', identity(staged_fingerprint))
                    receipt_inode = receipt.stat().st_ino
                    read_stamp = cleanup.path_stamp
                    receipt_stamp = read_stamp(receipt)
                    applications = self.root / session
                    self.installed = self.write(applications, 'Checklist.app/Contents/Resources/build-info.json',
                                                identity(self.fingerprint))
                    previous_path = '.Checklist-previous-20261127T000000Z-1.app/Contents/Resources/build-info.json'
                    previous = self.write(applications, previous_path, identity('c' * 64))
                    physical = checkout
                    processes, keeps, injected = [], [], []

                    def inject():
                        self.assertEqual(injected, [])
                        injected.append(physical)
                        nested = physical / 'src/nested'
                        actions = {
                            'persistent marker': lambda: cleanup.write_marker(
                                physical, session, 'another ticket', tickets=['CL-21']),
                            'withdrawn release': lambda: (physical / cleanup.WORKSPACE_MARKER).rename(
                                self.root / f'{session}-withdrawn.json'),
                            'installed fingerprint': lambda: self.installed.write_bytes(identity(staged_fingerprint)),
                            'rollback fingerprint': lambda: previous.write_bytes(identity(staged_fingerprint)),
                            'process': lambda: processes.append(nested / 'work.py'),
                            'new nested work': lambda: self.write(nested, 'new.py', b'newly authored'),
                            'new nested marker': lambda: cleanup.write_marker(
                                nested, session, 'newly protected', tickets=['CL-22']),
                            'keep': lambda: keeps.append(physical),
                            'shared receipt replacement': lambda: self.write(
                                receipt.parent, 'replacement', identity(self.fingerprint)).replace(receipt),
                            'shared receipt in-place installed': lambda: receipt.write_bytes(identity(self.fingerprint)),
                            'shared receipt in-place nonmatching': lambda: receipt.write_bytes(
                                identity(staged_fingerprint, note='edited')),
                            'same-size work edit': lambda: (nested / 'work.py').write_bytes(b'new'),
                        }
                        actions[case]()

                    stage_source, read_stat = cleanup.ScratchTrash.stage, os.lstat
                    check_policy = cleanup.check_staged_policy
                    confirm_round = cleanup.confirm_staged_round
                    checkout_round_checks = 0

                    def stage(trash, path):
                        nonlocal physical
                        if path != checkout:
                            return stage_source(trash, path)
                        if phase == 'before stage':
                            inject()
                        physical = stage_source(trash, path)
                        self.assertEqual(physical.parent, checkout.parent)
                        self.assertTrue(cleanup.RETIRING_NAME.fullmatch(physical.name))
                        self.assertFalse(checkout.exists())
                        if phase == 'after stage':
                            inject()
                        return physical

                    def stamp(path, *args, **kwargs):
                        observed = read_stat(path, *args, **kwargs)
                        # The full walk has already read the nested folder's
                        # stamp and its list of children by the time it visits this file.
                        if (phase == 'during validation' and not injected and physical != checkout
                                and Path(path) == physical / 'src/nested/work.py'):
                            inject()
                        return observed

                    def policy(actual, *args):
                        check_policy(actual, *args)
                        if phase == 'before commit' and case != 'process' and not injected and physical in actual:
                            inject()

                    def confirm(*args):
                        nonlocal checkout_round_checks
                        confirm_round(*args)
                        # The new process is the case that must be detected
                        # after the final shared receipt observation.
                        if physical != checkout and physical.is_dir():
                            checkout_round_checks += 1
                        if (phase == 'before commit' and case == 'process' and not injected
                                and checkout_round_checks == 2):
                            inject()

                    def receipt_metadata(path, *, follow_symlinks=False):
                        # Isolate the content comparison from the inode and timestamp checks.
                        if case == 'shared receipt in-place nonmatching' and Path(path) == receipt:
                            return receipt_stamp
                        return read_stamp(path, follow_symlinks=follow_symlinks)

                    with patch.object(cleanup.ScratchTrash, 'stage', new=stage), \
                         patch.object(os, 'lstat', side_effect=stamp), \
                         patch.object(cleanup, 'path_stamp', side_effect=receipt_metadata), \
                         patch.object(cleanup, 'check_staged_policy', side_effect=policy), \
                         patch.object(cleanup, 'confirm_staged_round', side_effect=confirm):
                        code, rows = self.run_cleanup(apply=True, session_id=session, keep=keeps,
                                                      process_reader=lambda: list(processes))

                    self.assertEqual(len(injected), 1)
                    self.assertEqual(injected[0], checkout if phase == 'before stage' else physical)
                    self.assertEqual(code, 1)
                    held = next(row for row in rows if row.get('path') == str(checkout))
                    self.assertEqual(held['action'], 'kept_error')
                    self.assertEqual(held['moved_count'], 0)
                    self.assertEqual(held['destinations'], [])
                    self.assertTrue(held['reason'])
                    self.assertTrue(checkout.is_dir())
                    self.assertFalse(physical.exists())
                    expected_payload = b'new' if case == 'same-size work edit' else b'old'
                    self.assertEqual((checkout / 'src/nested/work.py').read_bytes(), expected_payload)
                    if case == 'new nested work':
                        self.assertEqual((checkout / 'src/nested/new.py').read_bytes(), b'newly authored')
                    if case == 'new nested marker':
                        self.assertFalse(cleanup.read_marker(checkout / 'src/nested')['released'])
                    if case.startswith('shared receipt in-place'):
                        self.assertEqual(receipt.stat().st_ino, receipt_inode)
                    if case == 'shared receipt in-place nonmatching':
                        self.assertIn('shared round contents changed', held['reason'])
                    expected_moves = [] if case in round_wide else [str(sibling)]
                    self.assertEqual([row['source'] for row in rows if row['action'] == 'trash_move'],
                                     expected_moves)
                    self.assertEqual(sibling.is_dir(), case in round_wide)

    def test_released_workspace_moves_unrecorded_nested_staging_names(self):
        workspace = self.item('released')
        self.mark(workspace, release=True)
        paths = (
            '.fixture.checklist-retiring-' + '1' * 32,
            'fixtures/trash/..build-' + '2' * 32 + '.checklist-retiring-' + '3' * 32,
            'fixtures/shared/session/scratchpad/round/.checklist-retiring-' + '4' * 32,
        )
        for relative in paths:
            self.write(workspace, relative + '/payload', relative.encode())

        code, rows = self.run_cleanup()
        self.assertEqual(code, 0)
        row, = rows
        self.assertEqual(row['eligible_paths'], [str(workspace)])
        self.assertNotIn('recovery_path', row)
        code, rows = self.run_cleanup(apply=True)
        self.assertEqual(code, 0)
        move, = [row for row in rows if row['action'] == 'trash_move']
        self.assertFalse(workspace.exists())
        for relative in paths:
            self.assertEqual((Path(move['trash']) / relative / 'payload').read_bytes(), relative.encode())

    def test_released_workspace_can_move_fixtures_outside_reserved_staging_names(self):
        workspace = self.item('released')
        self.mark(workspace, release=True)
        relative = 'fixtures/trash/.fixture-retiring-' + '1' * 32 + '/payload'
        self.write(workspace, relative, b'fixture bytes')

        code, rows = self.run_cleanup(apply=True)

        self.assertEqual(code, 0)
        move, = [row for row in rows if row['action'] == 'trash_move']
        self.assertFalse(workspace.exists())
        self.assertEqual((Path(move['trash']) / relative).read_bytes(), b'fixture bytes')

    def assert_interrupted_stage_survives_release(self, ticket_release):
        class InterruptedRetirement(Exception):
            pass

        workspace = self.item('checkout')
        self.write(workspace, 'notes.txt', b'private notes keep this partial')
        selected = self.write(workspace, '.build/output.o', b'generated output').parent
        stage = cleanup.ScratchTrash.stage
        rename = cleanup.ScratchTrash.rename_exclusive
        staged_paths = []

        def check_prepared_record(trash, source, destination):
            nonce = cleanup.stage_nonce(destination)
            self.assertEqual(source, selected)
            self.assertFalse(destination.exists())
            record = cleanup.read_stage_records()[nonce]
            self.assertEqual(Path(record.pop('destination')).parent, self.trash)
            self.assertGreater(record.pop('allocated_bytes'), 0)
            self.assertEqual(record, {
                'version': 2, 'nonce': nonce, 'state': 'written', 'name': destination.name, 'path': str(destination),
                'identity': cleanup.stage_identity(cleanup.path_stamp(source)), 'source': str(source),
                'source_parent': cleanup.stage_parent_identity(cleanup.path_stamp(source.parent)),
                'destination_parent': cleanup.stage_parent_identity(cleanup.path_stamp(self.trash)),
            })
            rename(trash, source, destination)

        def interrupt_after_stage(trash, path):
            staged_paths.append(stage(trash, path))
            raise InterruptedRetirement

        with patch.object(cleanup.ScratchTrash, 'stage', new=interrupt_after_stage), \
             patch.object(cleanup.ScratchTrash, 'rename_exclusive', new=check_prepared_record):
            with self.assertRaises(InterruptedRetirement):
                self.run_cleanup(apply=True)
        staged, = staged_paths
        self.assertFalse(selected.exists())
        self.write(workspace, '.!.checklist-retiring-' + '8' * 32, b'unverified lookalike')
        cleanup.write_marker(workspace, 'session', 'fixture workspace', tickets=['CL-528'])
        if ticket_release:
            with redirect_stdout(io.StringIO()):
                self.assertEqual(cleanup.release_finished([workspace], 'session', lambda _: {'CL-528': 'done'}), 0)
        else:
            cleanup.write_marker(workspace, 'session', release=True)

        for apply in (False, True):
            code, rows = self.run_cleanup(apply=apply)
            self.assertEqual(code, 0)
            row, = rows
            self.assertEqual(row['recovery_path'], str(staged))
            self.assertEqual(row['recovery_provenance'], 'recorded')
            self.assertEqual(row['eligible_paths'], [])
        self.assertEqual((staged / 'output.o').read_bytes(), b'generated output')
        self.assertEqual(list(self.trash.iterdir()), [])

    def test_real_partial_stage_survives_later_workspace_release(self):
        self.assert_interrupted_stage_survives_release(ticket_release=False)

    def test_real_partial_stage_survives_later_ticket_release(self):
        self.assert_interrupted_stage_survives_release(ticket_release=True)

    def test_recovery_record_for_different_inode_does_not_confirm_a_lookalike(self):
        workspace = self.item('checkout')
        output = self.write(workspace, '.build/output.o', b'original build')
        staged = cleanup.ScratchTrash().stage(output)
        original = self.root / 'original-payload'
        staged.rename(original)
        self.write(staged.parent, staged.name, b'new occupant')
        self.mark(workspace, release=True)

        code, rows = self.run_cleanup()

        self.assertEqual(code, 0)
        row, = rows
        self.assertEqual(row['recovery_path'], str(staged))
        self.assertEqual(row['recovery_provenance'], 'unverified')
        self.assertEqual(row['eligible_paths'], [])
        self.assertEqual(original.read_bytes(), b'original build')
        self.assertEqual(staged.read_bytes(), b'new occupant')

    def test_unavailable_entry_or_parent_birth_preserves_the_recorded_inode(self):
        for missing in ('entry', 'parent'):
            with self.subTest(missing=missing):
                workspace = self.item('checkout-' + missing)
                payload = self.write(workspace, '.build/output.o', b'fixture bytes')
                target = (payload if missing == 'entry' else payload.parent).lstat()
                stamp = cleanup.metadata_stamp

                def hide_birth(metadata):
                    observed = stamp(metadata)
                    if (metadata.st_dev, metadata.st_ino) == (target.st_dev, target.st_ino):
                        return (*observed[:6], None, observed[7])
                    return observed

                with patch.object(cleanup, 'metadata_stamp', new=hide_birth):
                    staged = cleanup.ScratchTrash().stage(payload)
                    self.mark(workspace, release=True)
                    for apply in (False, True):
                        code, rows = self.run_cleanup(apply=apply)
                        self.assertEqual(code, 0)
                        row = next(row for row in rows if row['path'] == str(workspace))
                        self.assertEqual(row['recovery_path'], str(staged))
                        self.assertEqual(row['recovery_provenance'], 'unverified')
                        self.assertEqual(row['planned_move_count'], 0)
                    ordinary = staged.rename(staged.with_name('ordinary-name'))
                    code, rows = self.run_cleanup()
                    self.assertEqual(code, 0)
                    row = next(row for row in rows if row['path'] == str(workspace))
                    self.assertEqual(row['recovery_path'], str(ordinary))
                    self.assertEqual(row['recovery_provenance'], 'unverified')
                    self.assertEqual(row['eligible_paths'], [])
                    self.assertEqual(ordinary.read_bytes(), b'fixture bytes')
                    workspace.rename(self.root / ('parked-' + missing))

    def test_return_to_source_name_resolves_intent_after_parent_rename(self):
        workspace = self.item('checkout')
        source = self.write(workspace, '.build/output.o', b'fixture bytes')
        staged = cleanup.ScratchTrash().stage(source)
        staged.rename(source)
        relocated = workspace.rename(workspace.with_name('relocated'))
        self.mark(relocated)

        code, rows = self.run_cleanup()
        self.assertEqual(code, 0)
        self.assertNotIn('recovery_path', rows[0])
        self.assertIn(cleanup.stage_nonce(staged), cleanup.read_stage_records())

        code, rows = self.run_cleanup(apply=True)
        self.assertEqual(code, 0)
        self.assertNotIn('recovery_path', rows[0])
        self.assertEqual(cleanup.read_stage_records(), {})
        self.assertEqual((relocated / '.build/output.o').read_bytes(), b'fixture bytes')

    def test_enclosing_rollback_closes_child_intent_with_parent(self):
        workspace = self.item('checkout')
        self.write(workspace, 'notes', b'private evidence')
        payload = self.write(workspace, '.build/output.o', b'fixture bytes')
        with patch.object(cleanup.ScratchTrash, 'stage', side_effect=KeyboardInterrupt):
            with self.assertRaises(KeyboardInterrupt):
                self.run_cleanup(apply=True)
        child_nonce, = cleanup.read_stage_records()
        self.mark(workspace, release=True)

        batches = []
        append = cleanup.append_stage_journal

        def observe(records):
            journal = cleanup.stage_records_path()
            offset = journal.stat().st_size
            append(records)
            batches.append([json.loads(line) for line in journal.read_bytes()[offset:].splitlines() if line])

        def refuse(paths, *, staged):
            self.assertEqual(paths, [workspace])
            self.assertTrue((staged / '.build/output.o').is_file())
            raise ValueError('synthetic Trash refusal')

        with patch.object(cleanup, 'append_stage_journal', new=observe):
            code, rows = self.run_cleanup(apply=True, mover=refuse)

        self.assertEqual(code, 1)
        self.assertEqual(rows[0]['reason'], 'synthetic Trash refusal')
        intent, closing = batches
        self.assertEqual(len(intent), 1)
        self.assertEqual({row['nonce']: row['state'] for row in closing},
                         {intent[0]['nonce']: 'restored', child_nonce: 'restored'})
        self.assertEqual(cleanup.read_stage_records(), {})
        self.assertEqual(payload.read_bytes(), b'fixture bytes')

    def test_hard_link_at_planned_trash_destination_does_not_finish_stage(self):
        workspace = self.item('checkout')
        source = self.write(workspace, '.build/output.o', b'fixture bytes')
        self.write(workspace, 'notes', b'private evidence')
        (source.parent / 'retained-link').symlink_to('missing')
        self.trash = self.item('trash-root', qualification=True)
        self.mark(self.trash)
        stage = cleanup.ScratchTrash.stage
        staged_paths = []

        def interrupt_after_stage(trash, path):
            self.assertEqual(path, source)
            staged_paths.append(stage(trash, path))
            raise KeyboardInterrupt

        with patch.object(cleanup.ScratchTrash, 'stage', new=interrupt_after_stage):
            with self.assertRaises(KeyboardInterrupt):
                self.run_cleanup(apply=True)
        staged, = staged_paths
        record, = cleanup.read_stage_records().values()
        destination = Path(record['destination'])
        os.link(staged, destination)

        for apply in (False, True, False):
            code, rows = self.run_cleanup(apply=apply)
            self.assertEqual(code, 0)
            row = next(row for row in rows if row['path'] == str(workspace))
            self.assertEqual(row['recovery_path'], str(staged))
            self.assertEqual(row['recovery_provenance'], 'unverified')
            at_destination = next(row for row in rows if row['path'] == str(self.trash))
            self.assertEqual(at_destination['recovery_path'], str(destination))
            self.assertEqual(at_destination['recovery_provenance'], 'unverified')
            self.assertIn(record['nonce'], cleanup.read_stage_records())
        self.assertEqual(staged.read_bytes(), b'fixture bytes')
        self.assertEqual(destination.read_bytes(), b'fixture bytes')

    def test_foreign_inode_at_reserved_stage_name_prevents_intent_closure(self):
        workspace = self.item('checkout')
        source = self.write(workspace, '.build/output.o', b'fixture bytes')
        with patch.object(cleanup.ScratchTrash, 'rename_exclusive', side_effect=KeyboardInterrupt):
            with self.assertRaises(KeyboardInterrupt):
                cleanup.ScratchTrash().stage(source)
        record, = cleanup.read_stage_records().values()
        counterexample = Path(record['path'])
        counterexample.write_bytes(b'other entry')
        os.link(source, source.with_name('ordinary-alias.o'))
        self.mark(workspace, release=True)

        code, rows = self.run_cleanup(apply=True)
        self.assertEqual(code, 0)
        row, = rows
        self.assertEqual(row['recovery_path'], str(counterexample))
        self.assertEqual(row['recovery_provenance'], 'unverified')
        self.assertEqual({entry['recovery_path'] for entry in row['recovery_entries']},
                         {str(counterexample), str(source), str(source.with_name('ordinary-alias.o'))})
        self.assertTrue(all(entry['recovery_provenance'] == 'unverified' for entry in row['recovery_entries']))
        self.assertIn(record['nonce'], cleanup.read_stage_records())

    def test_confirmed_trash_rename_keeps_multiply_linked_intent_open(self):
        workspace = self.item('checkout')
        source = self.write(workspace, '.build/output.o', b'fixture bytes')
        self.write(workspace, 'notes', b'private evidence')
        (source.parent / 'retained-link').symlink_to('missing')
        alias = self.root / 'external-alias.o'
        os.link(source, alias)

        code, rows = self.run_cleanup(apply=True)

        self.assertEqual(code, 0)
        move, = [row for row in rows if row['action'] == 'trash_move']
        self.assertEqual(move['source'], str(source))
        destination = Path(move['trash'])
        self.assertEqual(destination.stat().st_ino, alias.stat().st_ino)
        self.assertEqual(destination.stat().st_nlink, 2)
        record, = cleanup.read_stage_records().values()
        self.assertEqual(record['destination'], str(destination))

    def test_link_count_observation_protects_all_identity_matches_in_a_scan(self):
        workspace = self.item('checkout')
        source = self.write(workspace, '.build/output.o', b'fixture bytes')
        with patch.object(cleanup.ScratchTrash, 'rename_exclusive', side_effect=KeyboardInterrupt):
            with self.assertRaises(KeyboardInterrupt):
                cleanup.ScratchTrash().stage(source)
        before_link = cleanup.path_stamp(source)
        alias = workspace / 'other-parent/alias.o'
        alias.parent.mkdir()
        os.link(source, alias)
        inventory = {source: before_link, alias: cleanup.path_stamp(alias)}
        records = cleanup.stage_index()

        recovery = cleanup.recovery_summary(inventory.items(), records)
        self.assertEqual({entry['recovery_path']: entry['recovery_provenance']
                          for entry in recovery['recovery_entries']},
                         {str(source): 'unverified', str(alias): 'unverified'})
        self.assertEqual(cleanup.planned_stage_outcomes({'inventory': inventory, 'moves': []}, records), ({}, {}))

    def test_enclosing_finish_keeps_intent_linked_at_completion_open(self):
        workspace = self.item('checkout')
        source = self.write(workspace, '.build/output.o', b'fixture bytes')
        with patch.object(cleanup.ScratchTrash, 'rename_exclusive', side_effect=KeyboardInterrupt):
            with self.assertRaises(KeyboardInterrupt):
                cleanup.ScratchTrash().stage(source)
        nonce, = cleanup.read_stage_records()
        self.mark(workspace, release=True)
        rename = cleanup.ScratchTrash.rename_exclusive

        def link_after_move(trash, staged, destination):
            rename(trash, staged, destination)
            if destination.parent == self.trash:
                os.link(destination / source.relative_to(workspace), self.root / 'late-alias.o')

        with patch.object(cleanup.ScratchTrash, 'rename_exclusive', new=link_after_move):
            code, rows = self.run_cleanup(apply=True)

        self.assertEqual(code, 0)
        move, = [row for row in rows if row['action'] == 'trash_move']
        moved = Path(move['trash'])
        self.assertEqual(set(cleanup.read_stage_records()), {nonce})
        self.qualification = self.trash
        code, rows = self.run_cleanup()
        self.assertEqual(code, 0)
        row = next(row for row in rows if row['path'] == str(moved))
        self.assertEqual(row['recovery_path'], str(moved / source.relative_to(workspace)))
        self.assertEqual(row['recovery_provenance'], 'unverified')
        self.assertEqual(row['eligible_paths'], [])

    def test_rollback_keeps_multiply_linked_intent_open(self):
        workspace = self.item('checkout')
        source = self.write(workspace, '.build/output.o', b'fixture bytes')
        self.write(workspace, 'notes', b'private evidence')
        (source.parent / 'retained-link').symlink_to('missing')
        os.link(source, self.root / 'external-alias.o')

        def refuse(paths, *, staged):
            self.assertEqual(paths, [source])
            self.assertTrue(staged.is_file())
            raise ValueError('synthetic Trash refusal')

        code, rows = self.run_cleanup(apply=True, mover=refuse)
        self.assertEqual(code, 1)
        record, = cleanup.read_stage_records().values()
        self.assertEqual(record['source'], str(source))

        code, rows = self.run_cleanup()
        self.assertEqual(code, 0)
        self.assertEqual(rows[0]['recovery_path'], str(source))
        self.assertEqual(rows[0]['recovery_provenance'], 'unverified')
        self.assertEqual(rows[0]['eligible_paths'], [])

    def test_held_intent_refreshes_link_count_inside_journal_writer(self):
        workspace = self.item('checkout')
        source = self.write(workspace, '.build/output.o', b'fixture bytes')
        with patch.object(cleanup.ScratchTrash, 'rename_exclusive', side_effect=KeyboardInterrupt):
            with self.assertRaises(KeyboardInterrupt):
                cleanup.ScratchTrash().stage(source)
        nonce, = cleanup.read_stage_records()
        self.mark(workspace)
        append = cleanup.append_stage_journal

        def link_at_append(records):
            records = list(records)
            self.assertEqual([proof.intent['nonce'] for proof in records], [nonce])
            os.link(source, self.root / 'new-outside-link.o')
            append(records)

        with patch.object(cleanup, 'append_stage_journal', new=link_at_append):
            code, rows = self.run_cleanup(apply=True)

        self.assertEqual(code, 0)
        self.assertFalse(any(row['action'] == 'trash_move' for row in rows))
        self.assertIn(nonce, cleanup.read_stage_records())
        code, rows = self.run_cleanup()
        self.assertEqual(code, 0)
        self.assertEqual(rows[0]['recovery_path'], str(source))
        self.assertEqual(rows[0]['recovery_provenance'], 'unverified')

    def test_each_terminal_row_refreshes_its_own_link_count(self):
        workspace = self.item('checkout')
        sources = {self.write(workspace, '.build/first.o'), self.write(workspace, '.build/second.o')}
        with patch.object(cleanup.ScratchTrash, 'rename_exclusive', side_effect=KeyboardInterrupt):
            for source in sorted(sources):
                with self.assertRaises(KeyboardInterrupt):
                    cleanup.ScratchTrash().stage(source)
        self.mark(workspace)
        fresh = cleanup.fresh_stage_settlement
        linked = []

        def link_the_next_file(proof):
            result = fresh(proof)
            if not linked:
                other, = sources - {proof.path}
                os.link(other, self.root / 'other-link.o')
                linked.append(other)
            return result

        with patch.object(cleanup, 'fresh_stage_settlement', new=link_the_next_file):
            code, rows = self.run_cleanup(apply=True)

        self.assertEqual(code, 0)
        self.assertFalse(any(row['action'] == 'trash_move' for row in rows))
        record, = cleanup.read_stage_records().values()
        self.assertEqual(record['source'], str(linked[0]))

    def test_unused_intent_rechecks_original_name_after_preflight_stops(self):
        workspace = self.item('checkout')
        source = self.write(workspace, '.build/output.o', b'fixture bytes')
        self.write(workspace, 'notes', b'private bytes')
        (source.parent / 'retained-link').symlink_to('missing')
        samples = iter([[], [workspace]])
        append = cleanup.append_stage_journal
        renamed = source.with_name('renamed-output.o')

        def rename_before_unused_row(records):
            records = list(records)
            if any(isinstance(proof, cleanup.StageSettlement) and proof.outcome == 'unused' for proof in records):
                source.rename(renamed)
            append(records)

        with patch.object(cleanup, 'append_stage_journal', new=rename_before_unused_row):
            code, rows = self.run_cleanup(apply=True, process_reader=lambda: next(samples))

        self.assertEqual(code, 1)
        self.assertFalse(any(row['action'] == 'trash_move' for row in rows))
        self.assertEqual(renamed.read_bytes(), b'fixture bytes')
        record, = cleanup.read_stage_records().values()
        self.assertEqual(record['source'], str(source))
        code, rows = self.run_cleanup()
        self.assertEqual(code, 0)
        self.assertEqual(rows[0]['recovery_path'], str(renamed))
        self.assertEqual(rows[0]['recovery_provenance'], 'recorded')

    def test_finished_trash_move_closes_stage_record(self):
        workspace = self.item('released')
        self.mark(workspace, release=True)
        self.write(workspace, 'payload', b'workspace bytes')

        code, rows = self.run_cleanup(apply=True)
        move, = [row for row in rows if row['action'] == 'trash_move']
        self.assertEqual(code, 0)
        self.assertEqual(cleanup.read_stage_records(), {})
        relocated = Path(move['trash']).rename(workspace.with_name('restored-elsewhere'))

        code, rows = self.run_cleanup()
        self.assertEqual(code, 0)
        row, = rows
        self.assertEqual(row['eligible_paths'], [str(relocated)])
        self.assertNotIn('recovery_path', row)

    def test_successful_restore_closes_stage_record(self):
        workspace = self.item('released')
        self.mark(workspace, release=True)
        self.write(workspace, 'payload', b'workspace bytes')

        def refuse_trash(paths, *, staged):
            self.assertTrue(staged.is_dir())
            raise ValueError('synthetic Trash refusal')

        code, rows = self.run_cleanup(apply=True, mover=refuse_trash)
        self.assertEqual(code, 1)
        self.assertEqual(rows[0]['reason'], 'synthetic Trash refusal')
        self.assertEqual(cleanup.read_stage_records(), {})
        relocated = workspace.rename(workspace.with_name('restored-elsewhere'))

        code, rows = self.run_cleanup()
        self.assertEqual(code, 0)
        row, = rows
        self.assertEqual(row['eligible_paths'], [str(relocated)])
        self.assertNotIn('recovery_path', row)
        self.assertEqual((relocated / 'payload').read_bytes(), b'workspace bytes')

    def test_retry_closes_unused_stage_intent_left_by_sync_failure(self):
        workspace = self.item('released')
        self.mark(workspace, release=True)
        self.write(workspace, 'payload', b'workspace bytes')

        with patch.object(os, 'fsync', side_effect=OSError('synthetic stage journal sync failure')):
            code, rows = self.run_cleanup(apply=True)
        self.assertEqual(code, 1)
        self.assertFalse(any(row['action'] == 'trash_move' for row in rows))
        old_intent, = cleanup.read_stage_records().values()
        self.assertEqual(old_intent['source'], str(workspace))
        self.assertTrue(workspace.is_dir())

        code, rows = self.run_cleanup(apply=True)
        self.assertEqual(code, 0)
        move, = [row for row in rows if row['action'] == 'trash_move']
        self.assertEqual(cleanup.read_stage_records(), {})
        relocated = Path(move['trash']).rename(workspace.with_name('restored-elsewhere'))

        code, rows = self.run_cleanup()
        self.assertEqual(code, 0)
        row, = rows
        self.assertEqual(row['eligible_paths'], [str(relocated)])
        self.assertNotIn('recovery_path', row)

    def test_interrupted_trash_receipt_recognizes_planned_destination(self):
        workspace = self.item('released')
        self.mark(workspace, release=True)
        self.write(workspace, 'payload', b'workspace bytes')
        rename = cleanup.ScratchTrash.rename_exclusive

        def interrupt_after_trash_move(trash, source, destination):
            rename(trash, source, destination)
            if destination.parent == self.trash:
                raise KeyboardInterrupt

        with patch.object(cleanup.ScratchTrash, 'rename_exclusive', new=interrupt_after_trash_move):
            with self.assertRaises(KeyboardInterrupt):
                self.run_cleanup(apply=True)

        destination, = self.trash.iterdir()
        record, = cleanup.read_stage_records().values()
        self.assertEqual(record['destination'], str(destination))
        self.qualification = self.trash

        code, rows = self.run_cleanup()
        self.assertEqual(code, 0)
        row, = rows
        self.assertEqual(row['eligible_paths'], [str(destination)])
        self.assertNotIn('recovery_path', row)

    def test_interrupted_whole_workspace_reports_actual_staged_name(self):
        for source in ('released', 'long-name-' + 'r' * 210):
            with self.subTest(source=source):
                workspace = self.item(source)
                self.mark(workspace, release=True)
                self.write(workspace, 'src/unique', b'keep this')
                staged = cleanup.ScratchTrash().stage(workspace)

                code, rows = self.run_cleanup(apply=True)

                self.assertEqual(code, 0)
                row = next(row for row in rows if row.get('path') == str(staged))
                self.assertEqual(row['reason'], cleanup.recovery_reason(staged))
                self.assertEqual(row['eligible_paths'], [])
                self.assertEqual((staged / 'src/unique').read_bytes(), b'keep this')
                self.assertFalse(any(row['action'] == 'trash_move' for row in rows))

    def test_interrupted_partial_cleanup_reports_actual_staged_entry(self):
        workspace = self.item('checkout')
        self.write(workspace, 'notes', b'private retained notes')
        source = self.write(workspace, '.build/deep/output.o', b'generated output')
        staged = cleanup.ScratchTrash().stage(source)

        code, rows = self.run_cleanup(apply=True)

        self.assertEqual(code, 0)
        row, = rows
        self.assertEqual(row['reason'], cleanup.recovery_reason(staged))
        self.assertEqual(row['eligible_paths'], [])
        self.assertEqual(staged.read_bytes(), b'generated output')

    def test_retiring_candidate_in_explicit_trash_root_reports_recovery_path(self):
        # The production destination is a direct rename. An explicitly
        # enumerated Trash entry can nevertheless carry a stage name.
        self.qualification = self.trash
        workspace = self.item('qualification', qualification=True)
        self.mark(workspace, release=True)
        self.write(workspace, 'payload', b'keep this')
        staged = cleanup.ScratchTrash().stage(workspace)

        code, rows = self.run_cleanup()

        self.assertEqual(code, 0)
        row, = rows
        self.assertEqual(row['path'], str(staged))
        self.assertEqual(row['reason'], cleanup.recovery_reason(staged))
        self.assertEqual(row['eligible_paths'], [])
        self.assertEqual((staged / 'payload').read_bytes(), b'keep this')

    def test_recovery_sibling_arriving_during_final_shared_scan_stops_move(self):
        container = self.item('round')
        self.write(container, '.build/cache/output.o')
        workspace = container / 'retired'
        payload = self.write(workspace, 'src/work.py', b'released work')
        self.mark(workspace, release=True)
        recovery = container / cleanup.staging_name(workspace, '5' * 32)
        confirm = cleanup.confirm_staged_round
        confirmations = 0

        def publish_after_closing_read(*args):
            nonlocal confirmations
            confirm(*args)
            confirmations += 1
            if confirmations == 2:
                self.write(recovery, 'payload', b'other staged work')

        with patch.object(cleanup, 'confirm_staged_round', new=publish_after_closing_read):
            code, rows = self.run_cleanup(apply=True)

        self.assertEqual(confirmations, 2)
        self.assertEqual(code, 1)
        row, = rows
        self.assertEqual(row['action'], 'kept_error')
        self.assertEqual(row['reason'], cleanup.recovery_reason(recovery))
        self.assertEqual(row['destinations'], [])
        self.assertEqual(payload.read_bytes(), b'released work')
        self.assertEqual((recovery / 'payload').read_bytes(), b'other staged work')
        self.assertEqual(list(self.trash.iterdir()), [])

    def test_staged_restore_collision_preserves_both_names_and_reports_recovery_path(self):
        checkout = self.item('checkout')
        self.mark(checkout, release=True)
        self.write(checkout, 'src/work', b'original work')
        stage_source = cleanup.ScratchTrash.stage

        def stage(trash, path):
            staged = stage_source(trash, path)
            self.write(checkout, 'src/work', b'separate work at reused name')
            self.write(staged, 'src/new', b'late work in staged workspace')
            return staged

        with patch.object(cleanup.ScratchTrash, 'stage', new=stage):
            code, rows = self.run_cleanup(apply=True)
        self.assertEqual(code, 1)
        held, = rows
        staged = Path(held['staged_path'])
        self.assertEqual(held['recovery_path'], str(staged))
        self.assertEqual(held['recovery_provenance'], 'recorded')
        self.assertIn(cleanup.stage_nonce(staged), cleanup.read_stage_records())
        self.assertEqual(held['destinations'], [])
        self.assertIn('original name occupied', held['reason'])
        self.assertIn(str(staged), held['reason'])
        self.assertEqual((checkout / 'src/work').read_bytes(), b'separate work at reused name')
        self.assertEqual((staged / 'src/work').read_bytes(), b'original work')
        self.assertEqual((staged / 'src/new').read_bytes(), b'late work in staged workspace')

        # A later apply must leave the staged recovery name for reconciliation.
        code, rows = self.run_cleanup(apply=True)
        self.assertEqual(code, 0)
        recovery = next(row for row in rows if row.get('path') == str(staged))
        self.assertIn('interrupted retirement needs recovery', recovery['reason'])
        self.assertEqual(recovery['eligible_paths'], [])
        self.assertEqual(list(self.trash.iterdir()), [])

    def test_same_size_file_edit_with_preserved_mtime_at_stage_is_retained(self):
        item = self.item()
        target = self.write(item, '.build/object', b'old')
        (item / '.build/link').symlink_to('missing')
        self.write(item, 'hand-in.md', b'private')
        stage_source = cleanup.ScratchTrash.stage

        def stage(trash, path):
            self.assertEqual(path, target)
            stamp = path.stat()
            path.write_bytes(b'new')
            os.utime(path, ns=(stamp.st_atime_ns, stamp.st_mtime_ns))
            return stage_source(trash, path)

        with patch.object(cleanup.ScratchTrash, 'stage', new=stage):
            code, rows = self.run_cleanup(apply=True)
        self.assertEqual(code, 1)
        self.assertEqual(rows[0]['destinations'], [])
        self.assertEqual(target.read_bytes(), b'new')
        self.assertEqual(list(self.trash.iterdir()), [])

    def test_read_only_open_during_final_checks_keeps_workspace_and_moves_idle_sibling(self):
        checks = ('installed and rollback identities', 'selected-file bytes', 'staged inventory',
                  'shared confirmation')
        for layout in ('whole', 'partial'):
            for check in checks:
                if layout == 'whole' and check == 'selected-file bytes':
                    continue  # Only a standalone file needs a content hash after staging.
                with self.subTest(layout=layout, check=check), ExitStack() as stack:
                    session = f'{layout}-{checks.index(check)}'
                    container = self.item('round', session=session)
                    checkout, sibling = container / 'checkout', container / 'idle'
                    selected = self.write(checkout, 'src/work.py', b'old source\n')
                    retained = self.write(checkout, 'src/retained.md', b'uncommitted evidence')
                    self.write(sibling, 'src/work.py')
                    self.mark(sibling, session=session, release=True)
                    if layout == 'whole':
                        self.mark(checkout, session=session, release=True)
                        source = checkout
                    else:
                        (checkout / 'src/.git').mkdir()
                        source = selected
                    shared_receipt = self.write(container, 'shared/deep/build-info.json',
                                                json.dumps({'source_fingerprint': 'b' * 64}).encode())
                    staged = opened_path = handle = None
                    staged_observed = False

                    def open_for_reading():
                        nonlocal opened_path, handle
                        if not staged_observed or handle is not None:
                            return
                        if layout == 'whole':
                            opened_path = staged / selected.relative_to(checkout)
                        elif check == 'selected-file bytes':
                            opened_path = staged
                        else:
                            opened_path = retained
                        handle = stack.enter_context(opened_path.open('rb'))

                    stage_source, read_stamp = cleanup.ScratchTrash.stage, cleanup.path_stamp
                    observe_identity = cleanup.installation_observation
                    digest, match = cleanup.blob_id, cleanup.inventory_stamps_match

                    def stage(trash, path):
                        nonlocal staged
                        physical = stage_source(trash, path)
                        if path == source:
                            staged = physical
                        return physical

                    def identities(path):
                        observed = observe_identity(path)
                        if check == 'installed and rollback identities':
                            open_for_reading()
                        return observed

                    def file_hash(path):
                        value = digest(path)
                        if check == 'selected-file bytes' and path == staged:
                            open_for_reading()
                        return value

                    def inventory_matches(expected):
                        relevant = ((check == 'staged inventory' and staged in expected)
                                    or (check == 'shared confirmation' and str(shared_receipt) in expected))
                        if not (relevant and staged_observed and handle is None):
                            return match(expected)

                        def stamp_then_open(path, **options):
                            observed = read_stamp(path, **options)
                            open_for_reading()
                            return observed

                        with patch.object(cleanup, 'path_stamp', side_effect=stamp_then_open):
                            return match(expected)

                    def processes():
                        nonlocal staged_observed
                        if staged is not None and staged.exists():
                            staged_observed = True
                        return [opened_path] if handle is not None and not handle.closed else []

                    stack.enter_context(patch.object(cleanup.ScratchTrash, 'stage', new=stage))
                    stack.enter_context(patch.object(cleanup, 'installation_observation', side_effect=identities))
                    stack.enter_context(patch.object(cleanup, 'blob_id', side_effect=file_hash))
                    stack.enter_context(patch.object(cleanup, 'inventory_stamps_match', side_effect=inventory_matches))
                    code, rows = self.run_cleanup(apply=True, session_id=session, process_reader=processes)
                    self.assertIsNotNone(handle, f'fixture never opened a descriptor during {check}')
                    self.assertFalse(handle.closed)
                    self.assertEqual([row['source'] for row in rows if row['action'] == 'trash_move'],
                                     [str(sibling)])
                    self.assertEqual(code, 1)
                    held = next(row for row in rows if row.get('path') == str(checkout))
                    self.assertEqual(held['reason'], 'running process began using item; stopped')
                    self.assertEqual(held['destinations'], [])
                    self.assertFalse(staged.exists())
                    self.assertEqual(selected.read_bytes(), b'old source\n')
                    self.assertEqual(retained.read_bytes(), b'uncommitted evidence')
                    opened_original = selected if layout == 'whole' or check == 'selected-file bytes' else retained
                    self.assertEqual(os.fstat(handle.fileno()).st_ino, opened_original.stat().st_ino)
                    self.assertFalse(sibling.exists())

    def test_process_observations_fence_staging_and_trash_separately(self):
        item = self.item()
        source = self.write(item, '.build/object').parent
        self.write(item, 'hand-in.md')
        events = []
        original_stamp = cleanup.path_stamp
        original_stage = cleanup.ScratchTrash.stage
        original_rename = cleanup.ScratchTrash.rename_exclusive
        original_inventory = cleanup.inventory
        ticks = iter((10_000_000, 30_000_000, 45_000_000))
        timed_events = []

        def time_tick():
            timed_events.append(tuple(events))
            return next(ticks)

        def inventory(path, **options):
            entries = original_inventory(path, **options)
            if options.get('require_stable_directories'):
                events.append('final inventory')
            return entries

        def stamp(path, *, follow_symlinks=False):
            events.append('metadata')
            return original_stamp(path, follow_symlinks=follow_symlinks)

        def observe():
            events.append('source observation' if source.exists() else 'staged observation')
            return []

        def stage(trash, path):
            self.assertEqual(path, source)
            self.assertEqual(events[-2:], ['metadata', 'source observation'])
            return original_stage(trash, path)

        def rename(trash, physical, destination):
            if destination.parent == self.trash:
                self.assertEqual(events.count('staged observation'), 2)
                self.assertEqual(events[-2:], ['final inventory', 'staged observation'])
                earlier = events.index('staged observation')
                self.assertEqual(set(events[earlier + 1:-2]), {'metadata'})
            original_rename(trash, physical, destination)
            if destination.parent == self.trash:
                events.append('rename returned')

        with patch.object(cleanup, 'path_stamp', side_effect=stamp), \
             patch.object(cleanup, 'inventory', side_effect=inventory), \
             patch.object(cleanup.time, 'monotonic_ns', side_effect=time_tick), \
             patch.object(cleanup.ScratchTrash, 'stage', new=stage), \
             patch.object(cleanup.ScratchTrash, 'rename_exclusive', new=rename):
            result, records = self.run_cleanup(apply=True, process_reader=observe)
        self.assertEqual(result, 0)
        move, = (row for row in records if row['action'] == 'trash_move')
        self.assertEqual(move['source'], str(source))
        self.assertNotIn('final inventory', timed_events[0])
        self.assertEqual(timed_events[1][-1], 'final inventory')
        self.assertEqual(timed_events[2][-1], 'rename returned')
        self.assertEqual(move['final_gate_ms'], 35)
        self.assertEqual(move['residual_window_ms'], 15)

    def test_change_during_early_staged_process_observation_is_rechecked_before_trash(self):
        checkout = self.item('checkout')
        self.mark(checkout, release=True)
        self.write(checkout, 'src/nested/work.py', b'original')

        def observe():
            if not checkout.exists():
                staged, = checkout.parent.iterdir()
                self.write(staged, 'src/nested/new.py', b'new work during the observation')
            return []

        code, rows = self.run_cleanup(apply=True, process_reader=observe)
        self.assertEqual(code, 1)
        held, = rows
        self.assertEqual(held['destinations'], [])
        self.assertEqual((checkout / 'src/nested/new.py').read_bytes(), b'new work during the observation')
        self.assertEqual(list(self.trash.iterdir()), [])

    def test_partial_move_cannot_adopt_an_unplanned_entry_in_its_parent(self):
        item = self.item()
        self.write(item, '.build/object')
        source = self.write(item, 'CompilationCache/payload')
        self.write(item, 'hand-in.md', b'evidence')
        account = cleanup.note_directory_changes
        added = item / 'new-work.txt'

        def after_rename(expected, shared, directories):
            if item in directories and not added.exists():
                added.write_bytes(b'newly authored work')
            account(expected, shared, directories)

        with patch.object(cleanup, 'note_directory_changes', side_effect=after_rename):
            code, rows = self.run_cleanup(apply=True)
        self.assertEqual(code, 1)
        self.assertEqual([row['source'] for row in rows if row['action'] == 'trash_move'],
                         [str(item / '.build')])
        self.assertEqual(rows[-1]['reason'], 'remaining files changed during Trash move; stopped')
        self.assertEqual(added.read_bytes(), b'newly authored work')
        self.assertTrue(source.exists())

    def test_build_cache_container_respects_parent_and_foreign_scope(self):
        protected = self.item('marked-parent')
        legacy = self.item('ws123')
        qualified = self.item('qualified-parent')
        foreign = self.item('foreign-parent', session='other-session')
        self.write(qualified, 'build-info.json',
                   json.dumps({'source_fingerprint': self.fingerprint}).encode())
        self.mark(protected)
        for parent in (protected, legacy, qualified, foreign):
            self.write(parent, '.build/CACHEDIR.TAG')
            child = parent / 'released-child'
            self.write(child, 'notes.md')
            self.mark(child, session='other-session' if parent == foreign else 'session', release=True)
        result, records = self.run_cleanup(apply=True, include_released=True)
        self.assertEqual(result, 0)
        self.assertEqual({Path(row['path']) for row in records}, {protected, legacy, qualified})
        self.assertTrue(all(row['eligible_paths'] == [] for row in records))
        self.assertEqual(list(self.trash.iterdir()), [])

    def test_hand_release_retires_whole_folder(self):
        item = self.ticket_item('P-hand', ['CL-1'])
        self.mark(item, release=True)
        result, records = self.run_cleanup(apply=True, ticket_status_reader=fixture_ticket_status({'CL-1': 'done'}))
        self.assertEqual(result, 0)
        self.assertFalse(item.exists())
        self.assertEqual(next(r for r in records if r.get('path') == str(item))['moved_count'], 1)

    def test_release_ticket_and_release_done_cli_use_fake_read_only_cli(self):
        first = self.ticket_item('P-a', ['CL-1'], files=False)
        second = self.item('P-b')
        cleanup.write_marker(second, 'session', 'legacy fixture', tickets=['CL-7'])
        third = self.ticket_item('P-c', ['CL-8'], files=False)
        project = '00000000-0000-0000-0000-000000000201'
        ids = {'CL-1': '00000000-0000-0000-0000-000000000202',
               'CL-8': '00000000-0000-0000-0000-000000000203'}
        for item, key in ((first, 'CL-1'), (third, 'CL-8')):
            cleanup.write_marker(item, 'session', 'bound fixture',
                                 ticket_binding={'project_id': project, 'tickets': {key: ids[key]}})
        log = self.root / 'cli-calls.jsonl'
        fake = self.root / 'fake-checklist'
        fake.write_text('#!' + sys.executable + '\n' + '''import json, os, sys
method, arguments = sys.argv[2], json.loads(sys.argv[3])
with open(LOG, 'a') as out: out.write(json.dumps([os.getcwd(), sys.argv[1], method, arguments]) + "\\n")
statuses = {"CL-1": "done", "CL-8": "active"}
if method == "project_resolve": data = {"projects": [{"id": PROJECT}]}
elif method == "task_get": data = {"key": arguments["key"], "status_category": statuses.get(arguments["key"]),
                                   "id": IDS[arguments["key"]], "project_id": PROJECT}
else: sys.exit(3)
print(json.dumps({"data": data}))
'''.replace('LOG', repr(str(log))).replace('PROJECT', repr(project)).replace('IDS', repr(ids)))
        fake.chmod(0o755)
        common = ['clean_scratch.py', '--session-id', 'session', '--sessions-root', str(self.sessions),
                  '--qualification-root', str(self.qualification), '--repo', str(self.repo)]
        with patch.object(sys, 'argv', common + ['--release-done', '--cli', str(fake)]), redirect_stdout(io.StringIO()):
            self.assertEqual(cleanup.main(), 0)
        calls = [json.loads(line) for line in log.read_text().splitlines()]
        self.assertEqual({c[2] for c in calls}, {'project_resolve', 'task_get'})
        self.assertTrue(all(c[0] == str(self.repo) and c[1] == 'call' for c in calls))
        self.assertTrue(cleanup.read_marker(first)['released'])
        self.assertFalse(cleanup.read_marker(second)['released'])
        self.assertFalse(cleanup.read_marker(third)['released'])
        with patch.object(sys, 'argv', common + ['--release-ticket', 'CL-7']), redirect_stdout(io.StringIO()):
            self.assertEqual(cleanup.main(), 0)
        self.assertTrue(cleanup.ticket_released(second))
        self.assertFalse(cleanup.read_marker(third)['released'])

    def test_preview_of_held_and_ticket_released_roots_never_hashes(self):
        held = self.ticket_item('P-held', ['CL-3'])
        released = self.ticket_item('P-rel', ['CL-1'])
        cleanup.write_marker(released, 'session', release=True, released_for_tickets=['CL-1'])
        with patch.object(cleanup, 'blob_id', side_effect=AssertionError('preview hashed a held or released root')), \
             patch.object(cleanup, 'inventory', wraps=cleanup.inventory) as walked:
            result, records = self.run_cleanup()
        self.assertEqual(result, 0)
        self.assertNotIn(held, [c.args[0] for c in walked.call_args_list])
        by_name = {Path(r['path']).name: r for r in records}
        self.assertIn('persistent workspace marker', by_name['P-held']['reason'])
        self.assertEqual(by_name['P-held']['tickets'], ['CL-3'])
        self.assertGreater(by_name['P-held']['total_bytes'], 0)
        self.assertEqual(by_name['P-rel']['eligible_paths'], [str(released)])

    def test_size_report_totals_groups_and_warns_above_budget(self):
        scratch = self.item('sized');self.write(scratch, 'blob', b'x' * 100000)
        groups = cleanup.storage_groups(self.sessions, self.qualification, self.repo)
        self.assertEqual(groups['scratch'], [self.sessions / '-Users-Checklist/session/scratchpad'])
        sizes = cleanup.du_sizes(groups['scratch'] + [self.root / 'missing'])
        self.assertGreaterEqual(sizes[groups['scratch'][0]], 100000)
        for budget, warned in [(10, True), (10 ** 12, False)]:
            output, errors = io.StringIO(), io.StringIO()
            with redirect_stdout(output), patch('sys.stderr', errors):
                report = cleanup.storage_report(groups, budget)
            self.assertEqual(report['over_budget'], warned)
            self.assertEqual(json.loads(output.getvalue())['groups']['evidence'], 0)
            self.assertEqual('BUDGET EXCEEDED' in errors.getvalue(), warned)
        fake = cleanup.storage_report({'a': ['x'], 'b': ['y']}, 50e9, sizer=lambda paths: {p: 30 * 10 ** 9 for p in paths})
        self.assertEqual(fake['total_bytes'], 60 * 10 ** 9)

    def test_inventory_matches_pathlib_reference_walk(self):
        # CL-359 speed: the scandir walk keeps the exact keys, values and order.
        def reference(root):
            result = {}
            def visit(path):
                metadata = path.lstat()
                result[path] = (metadata.st_dev, metadata.st_ino, metadata.st_mode,
                                metadata.st_size, metadata.st_mtime_ns, metadata.st_ctime_ns,
                                getattr(metadata, 'st_birthtime', None) or None, metadata.st_nlink)
                if stat.S_ISDIR(metadata.st_mode):
                    for child in sorted(path.iterdir()):
                        visit(child)
            visit(root)
            return result
        item = self.item('walk')
        for name in ['B', 'a', 'a b', 'a.b', 'a-b', 'd/b/c', 'd/C/x', 'Z/.git/HEAD', '.build/o/1', '\u00e9', 'a0']:
            self.write(item, name, name.encode())
        (item / 'empty').mkdir()
        (item / 'dirlink').symlink_to(item / 'd')
        (item / 'dangling').symlink_to(item / 'missing')
        os.mkfifo(item / 'fifo')
        new, old = cleanup.inventory(item), reference(item)
        self.assertEqual(list(new.items()), list(old.items()))
        self.assertNotIn(item / 'dirlink' / 'b', new)
        loose = self.write(item, 'loose', b'1')
        self.assertEqual(list(cleanup.inventory(loose).items()), list(reference(loose).items()))
        with self.assertRaises(FileNotFoundError):
            cleanup.inventory(item / 'absent')

    def test_item_wide_hold_matches_per_file_plan(self):
        # Every item-wide hold returns what the per-file classification returns.
        held = self.item('held')
        for name, data in [('src/.git/config', b'g'), ('notes.md', b'unique'), ('.build/o', b'1234'),
                           ('source.py', b'new source\n'), ('ws1/x', b'legacy'), ('empty/.keep', b'')]:
            self.write(held, name, data)
        (held / 'link').symlink_to(held / 'notes.md')
        spare = self.item('spare', host='-Users-x--claude-spares-spare-a')
        self.write(spare, 'Package.swift', b'let package = Package(name: "Other")\n')
        self.write(spare, '.build/o', b'12')
        empty = self.item('empty-root')
        cases = [(held, {'now': time.time()}), (held, {'processes': [held]}), (held, {'keep': [held]}),
                 (held, {'fingerprint': None}), (spare, {'kind': 'spare'}), (empty, {'now': time.time()})]
        for item, options in cases:
            with self.subTest(item=item.name, options=sorted(options)):
                fast = self.plan(item, **dict(options))
                full = self.plan(item, exhaustive=True, **dict(options))
                self.assertNotEqual(fast['reason'], 'eligible build/Git bytes only; other bytes retained')
                self.assertEqual(fast, full)
        released = self.ticket_item('P-done', ['CL-1'])
        cleanup.write_marker(released, 'session', release=True, released_for_tickets=['CL-1'])
        self.assertEqual(self.plan(released), self.plan(released, exhaustive=True))

    def test_parallel_preview_output_matches_sequential_order(self):
        names = []
        for index in range(12):
            item = self.item(f'copy{index:02d}')
            self.write(item, 'src/.git/config', b'g');self.write(item, '.build/o', b'x' * index)
            self.write(item, 'notes.md', b'unique ' + bytes([65 + index]))
            names.append(item.name)
        self.ticket_item('P-held', ['CL-3'])
        outputs = []
        for workers in (1, 8):
            with patch.object(cleanup.preview_items, '__defaults__', (workers, None, None)):
                result, records = self.run_cleanup()
            self.assertEqual(result, 0)
            outputs.append(records)
        with patch.object(cleanup, 'preview_executor', wraps=cleanup.preview_executor) as pooled:
            result, records = self.run_cleanup(preview_pool=cleanup.preview_executor)
        self.assertEqual((result, pooled.call_count), (0, 1))
        outputs.append(records)
        self.assertEqual(outputs[0], outputs[1])
        self.assertEqual(outputs[0], outputs[2])
        self.assertEqual([Path(r['path']).name for r in outputs[0]], sorted(names + ['P-held']))
        self.assertTrue(all(r['eligible_paths'] for r in outputs[0] if r['path'].endswith(tuple(names))))

    def test_preview_sizes_in_background_and_apply_sizes_after_moves(self):
        scratch = self.item('sized');self.write(scratch, 'blob', b'x' * 100000)
        for name in range(40):
            self.write(scratch, f'many/{name}', b'y' * 5000)
        groups = cleanup.storage_groups(self.sessions, self.qualification, self.repo)
        background = cleanup.background_sizes(groups, chunk=3)
        for label, paths in groups.items():
            self.assertEqual(sum(background(paths).values()), sum(cleanup.du_sizes(paths).values()), label)
        common = ['clean_scratch.py', '--session-id', 'session', '--sessions-root', str(self.sessions),
                  '--qualification-root', str(self.qualification), '--repo', str(self.repo),
                  '--installed-info', str(self.installed), '--budget-gb', '0.00001']
        for mode, expected in [('--preview', 1), ('--apply', 0)]:
            output, errors = io.StringIO(), io.StringIO()
            with patch.object(sys, 'argv', common + [mode]), redirect_stdout(output), patch('sys.stderr', errors), \
                 patch.dict(os.environ, CHECKLIST_TRASH_DIR=str(self.trash)), \
                 patch.object(cleanup, 'running_paths', return_value=[]), \
                 patch.object(cleanup, 'git_objects', return_value=self.objects), \
                 patch.object(cleanup, 'background_sizes', wraps=cleanup.background_sizes) as sized:
                self.assertEqual(cleanup.main(), 0)
            self.assertEqual(sized.call_count, expected, mode)
            report = [json.loads(line) for line in output.getvalue().splitlines()][-1]
            self.assertEqual(report['action'], 'size_report')
            self.assertGreaterEqual(report['groups']['scratch'], 300000)
            self.assertTrue(report['over_budget'])
            self.assertIn('CLEANUP BUDGET EXCEEDED', errors.getvalue())

    # CL-376: faster helpers give the same values as the code they replace.
    def test_command_arguments_match_shlex_split(self):
        import shlex
        lines = ['/usr/bin/swift build --scratch-path=/a/.build', '  /bin/sh\t-c   run  ', '',
                 '/a/b "space file" --x=/c', "/a 'single quoted' /b", '/a\\ b /c', '/a "unmatched /b',
                 '/a\x0bb /c', '/a\rb\n/c', '/Applications/Some App.app/Contents/MacOS/Some App --flag',
                 '/a #not-a-comment /b', 'caf\u00e9\u00a0/x /y']
        for line in lines:
            with self.subTest(line=line):
                try: expected = shlex.split(line)
                except ValueError: expected = line.split()
                self.assertEqual(cleanup.command_arguments(line), expected)

    def test_used_items_match_the_parent_walk(self):
        item = self.item()
        roots = [item, item / '.build', Path(str(item) + '-other'), item / 'sub/deep', item.parent, Path('/')]
        paths = [item, item / '.build', item / '.build/a/b', item / '.buildx/a', Path(str(item) + '-other/file'),
                 Path(str(item) + '-other2'), item / 'sub', item / 'sub/deep/x', item.parent.parent, Path('/elsewhere/x')]
        for selected in [roots, roots[:3], roots[3:4], []]:
            for observed in [paths, paths[3:6], paths[-1:], []]:
                expected = {parent for path in observed for parent in (path, *path.parents) if parent in set(selected)}
                self.assertEqual(cleanup.used_items(observed, selected), expected)
                self.assertEqual(cleanup.used_items(observed, iter(selected)), expected)

    def test_tree_summary_matches_inventory(self):
        root = self.item('unknown', qualification=True)
        self.write(root, 'store/checklist.sqlite', b'unknown-store')
        self.write(root, 'a/b/c/file', b'x' * 3000)
        (root / 'empty/dir').mkdir(parents=True)
        outside = self.root / 'outside'; outside.mkdir(); self.write(outside, 'file', b'not counted' * 100)
        (root / 'link').symlink_to(outside)
        os.utime(root / 'a/b/c/file', (time.time() + 500, time.time() + 500))
        for path in [root, root / 'a/b/c/file', root / 'link', root / 'empty']:
            observed = cleanup.inventory(path)
            self.assertEqual(cleanup.tree_summary(path),
                             (max(max(entry[4], entry[5]) for entry in observed.values()),
                              sum(entry[3] for entry in observed.values() if not stat.S_ISDIR(entry[2]))))
        with self.assertRaises(OSError): cleanup.tree_summary(root / 'missing')

    def test_plan_reads_relative_parts_like_pathlib(self):
        # An item named like a build folder, and Git metadata below an item (CL-376 string parts).
        item = self.item('.build'); self.write(item, 'object', b'1'); self.write(item, 'deep/.git/config', b'2')
        decision = self.plan(item)
        self.assertEqual(decision['moves'], [item / 'object'])
        self.assertEqual(decision['reasons'], {'rebuildable build output/cache': 1,
                                               'Git metadata retained; checkout retirement belongs to CL-194': 1})
        self.assertEqual(decision, self.plan(item, exhaustive=True))

    def test_preview_splits_held_targets_for_sizing(self):
        held = self.item('held'); self.mark(held)
        for name in ['a/x/1', 'a/y/2', 'b/3', 'top']:
            self.write(held, name, b'z' * 20000)
        calls, reader = [], cleanup.du_sizes
        def read(paths):
            calls.extend(paths)
            return reader(paths)
        output = io.StringIO()
        with patch.object(sys, 'argv', ['clean_scratch.py', '--session-id', 'session', '--sessions-root', str(self.sessions),
                                        '--qualification-root', str(self.qualification), '--repo', str(self.repo),
                                        '--installed-info', str(self.installed), '--preview']), \
             redirect_stdout(output), patch('sys.stderr', io.StringIO()), \
             patch.object(cleanup, 'running_paths', return_value=[]), \
             patch.object(cleanup, 'git_objects', return_value=self.objects), \
             patch.object(cleanup, 'du_sizes', side_effect=read):
            self.assertEqual(cleanup.main(), 0)
        rows = [json.loads(line) for line in output.getvalue().splitlines()]
        row = next(r for r in rows if r.get('path') == str(held))
        self.assertEqual(row['total_bytes'], reader([held])[held])
        self.assertEqual(rows[-1]['groups']['scratch'], reader([self.sessions / '-Users-Checklist/session/scratchpad'])[
            self.sessions / '-Users-Checklist/session/scratchpad'])
        # The held root is sized by jobs two levels down, never by one du of the whole root.
        self.assertNotIn(held, calls)
        self.assertLessEqual({held / 'a/x', held / 'a/y', held / 'b/3', held / 'top'}, set(calls))
        self.assertEqual(len(calls), len(set(calls)))

    def test_background_du_starts_after_process_inspection(self):
        # Its own du arguments must never read as a process using an item.
        item = self.item('copy');self.write(item, '.build/o', b'1')
        events = []
        result, _ = self.run_cleanup(process_reader=lambda: events.append('inspect') or [],
                                     after_inspection=lambda: events.append('sizes'))
        self.assertEqual((result, events), (0, ['inspect', 'sizes']))


class ScratchJournalAndQuietRegressions(unittest.TestCase):
    setUp = CleanScratchTests.setUp
    item = CleanScratchTests.item
    write = CleanScratchTests.write
    mark = CleanScratchTests.mark
    run_cleanup = CleanScratchTests.run_cleanup
    cli = CleanScratchTests.cli

    def test_b6_unreadable_stage_journal_retains_released_worker(self):
        worker = self.item('released-worker')
        payload = self.write(worker, 'nested/src/file')
        self.mark(worker, release=True)
        with patch.dict(os.environ, CHECKLIST_TRASH_DIR=str(self.trash)):
            stage = cleanup.ScratchTrash().stage(payload.parent)
        journal = cleanup.stage_records_path()
        journal.chmod(0o200)
        try:
            status, rows = self.run_cleanup(apply=True)
            self.assertTrue(stage.is_dir(), 'worker moved while its genuine recovery stage was unreadable')
            self.assertEqual(status, 1)
            self.assertIn('journal', rows[-1]['reason'])
            self.assertEqual(list(self.trash.iterdir()), [])
        finally:
            journal.chmod(0o600)

    def test_b6_truncated_journal_keeps_recorded_stage_and_preview_read_only(self):
        worker = self.item('released-worker')
        payload = self.write(worker, 'nested/src/file')
        self.mark(worker, release=True)
        with patch.dict(os.environ, CHECKLIST_TRASH_DIR=str(self.trash)):
            stage = cleanup.ScratchTrash().stage(payload.parent)
        journal = cleanup.stage_records_path()
        with journal.open('ab') as output:
            output.write(b'{"incomplete":')
        journal_bytes = journal.read_bytes()
        for apply in (False, True):
            with self.subTest(apply=apply):
                code, rows = self.run_cleanup(apply=apply)
                self.assertEqual(code, 1)
                self.assertIn('incomplete final append', rows[-1]['reason'])
                self.assertTrue(stage.is_dir())
                self.assertEqual(journal.read_bytes(), journal_bytes)
                self.assertEqual(list(self.trash.iterdir()), [])

    def test_a2_mark_budget_reports_explicitly_kept_eligible_workspace(self):
        held = self.item('keep')
        self.write(held, 'payload', os.urandom(8192))
        self.mark(held, release=True)
        new = self.item('new')
        out = io.StringIO()
        args = self.cli() + ['--mark', str(new), '--purpose', 'workspace', '--ticket', 'CL-537',
                             '--budget-gb', '0', '--keep-qualified', str(held)]
        with patch.object(sys, 'argv', args), redirect_stdout(out), \
             patch.object(cleanup, 'git_objects', return_value=self.objects), \
             patch.object(cleanup, 'running_paths', return_value=[]), \
             patch.object(cleanup.time, 'time', return_value=self.now):
            self.assertEqual(cleanup.main(), 1)
        result = json.loads(out.getvalue())
        self.assertEqual(result['code'], 'OVER_BUDGET')
        match, = (row for row in result['retained'] if row['path'] == str(held))
        self.assertIn('explicitly retained', match['reason'])

    def test_a3_receipt_keeps_pending_journal_when_source_reappears(self):
        worker = self.item('released-worker')
        self.write(worker, 'payload', b'hand-in')
        self.mark(worker, release=True)
        rename = cleanup.ScratchTrash.rename_exclusive
        stat_path = cleanup.path_stamp

        def reappear(trash, source, destination):
            rename(trash, source, destination)
            if destination.parent == self.trash:
                self.write(worker, 'new-work', b'keep this')

        def hide_destination(path, **kwargs):
            if Path(path).parent == self.trash:
                raise PermissionError(errno.EPERM, 'fixture Trash invisibility')
            return stat_path(path, **kwargs)

        with patch.object(cleanup.ScratchTrash, 'rename_exclusive', new=reappear), \
             patch.object(cleanup, 'path_stamp', side_effect=hide_destination):
            _, rows = self.run_cleanup(apply=True)
        move, = [row for row in rows if row['action'] == 'trash_move']
        self.assertEqual(move['journal_state'], 'pending')
        self.assertIn(move['stage_nonce'], cleanup.read_stage_records())
        self.assertEqual((worker / 'new-work').read_bytes(), b'keep this')
        self.assertEqual((Path(move['trash']) / 'payload').read_bytes(), b'hand-in')

    def test_b7_release_preserves_concurrent_root_activity(self):
        worker = self.item('quiet-worker')
        self.write(worker, 'payload')
        self.mark(worker)
        sync = os.fsync
        injected = False

        def change_root_during_release(fd):
            nonlocal injected
            if not injected:
                os.utime(worker, (self.now - 10, self.now - 10))
                injected = True
            return sync(fd)

        with patch.object(os, 'fsync', side_effect=change_root_during_release):
            cleanup.write_marker(worker, 'session', release=True)
        self.assertTrue(injected)
        code, rows = self.run_cleanup(apply=True)
        self.assertEqual(code, 0)
        self.assertTrue(worker.is_dir(), 'marker update hid concurrent directory activity')
        self.assertIn('last 45 minutes', rows[-1]['reason'])
        self.assertEqual(list(self.trash.iterdir()), [])


class GitCheckoutRetirementTests(unittest.TestCase):
    setUp = CleanScratchTests.setUp
    item = CleanScratchTests.item
    write = CleanScratchTests.write
    mark = CleanScratchTests.mark
    plan = CleanScratchTests.plan
    run_cleanup = CleanScratchTests.run_cleanup

    def git(self, checkout, *args):
        env = {name: value for name, value in os.environ.items() if not name.startswith('GIT_')}
        env.update(GIT_CONFIG_NOSYSTEM='1', GIT_CONFIG_GLOBAL='/dev/null')
        return subprocess.run(
            ['git', '-C', str(checkout), '-c', 'user.name=Fixture User',
             '-c', 'user.email=fixture@example.invalid', '-c', 'core.hooksPath=/dev/null',
             '-c', 'commit.gpgsign=false', *args],
            check=True, capture_output=True, env=env,
        ).stdout

    def checkout(self, name):
        checkout = self.item(name)
        self.git(checkout, 'init', '-q', '--template=')
        return checkout

    def tracked_checkout(self, name):
        checkout = self.checkout(name)
        source = self.write(checkout, 'source.txt', b'committed work')
        self.git(checkout, 'add', '--', source.name)
        self.git(checkout, 'commit', '-qm', 'fixture')
        return checkout, source

    def assert_retained(self, checkout, message):
        code, rows = self.run_cleanup(apply=True)
        self.assertEqual(code, 0)
        self.assertTrue(checkout.exists(), f'checkout moved to Trash: {rows}')
        row, = [row for row in rows if row['path'] == str(checkout)]
        self.assertIn(message, row['reason'])
        self.assertEqual(row['eligible_paths'], [])
        self.assertEqual(list(self.trash.iterdir()), [])

    def test_idle_checkout_keeps_assume_unchanged_edit(self):
        checkout, source = self.tracked_checkout('assume-unchanged')
        self.git(checkout, 'update-index', '--assume-unchanged', source.name)
        source.write_bytes(b'private edit to an assume-unchanged file')
        self.assertEqual(self.git(checkout, 'status', '--porcelain=v1'), b'')
        self.now += 8 * 24 * 3600
        self.assert_retained(checkout, 'assume-unchanged')
        self.assertEqual(source.read_bytes(), b'private edit to an assume-unchanged file')

    def test_released_checkout_keeps_skip_worktree_edit(self):
        checkout, source = self.tracked_checkout('skip-worktree')
        self.git(checkout, 'update-index', '--skip-worktree', source.name)
        source.write_bytes(b'private edit to a skipped file')
        self.mark(checkout, release=True)
        self.assertEqual(self.git(checkout, 'status', '--porcelain=v1', '--untracked-files=no'), b'')
        self.assert_retained(checkout, 'skip-worktree')
        self.assertEqual(source.read_bytes(), b'private edit to a skipped file')

    def test_released_clean_checkout_keeps_local_history_and_stash(self):
        checkout, source = self.tracked_checkout('local-history')
        source.write_bytes(b'work saved only in a local stash')
        self.git(checkout, 'stash', 'push', '-qm', 'fixture stash')
        expected = self.git(checkout, 'rev-parse', 'refs/stash')
        self.mark(checkout, release=True)
        self.assertEqual(self.git(checkout, 'status', '--porcelain=v1', '--untracked-files=no'), b'')
        self.assert_retained(checkout, 'Git history')
        self.assertEqual(self.git(checkout, 'rev-parse', 'refs/stash'), expected)

    def test_idle_unmarked_empty_checkout_keeps_git_metadata(self):
        checkout = self.checkout('unmarked-git-metadata')
        self.now += 8 * 24 * 3600
        self.assert_retained(checkout, 'Git metadata')
        self.assertTrue((checkout / '.git/HEAD').is_file())


    def test_partial_cache_cleanup_keeps_uppercase_git_control_directory(self):
        folder = self.item('uppercase-git')
        control = self.write(folder, 'src/.build/tool/.GIT/config', b'fixture Git metadata')
        self.write(folder, 'notes', b'local notes')
        status, rows = self.run_cleanup(apply=True)
        self.assertEqual(status, 0, rows)
        self.assertTrue(control.is_file(), 'cache cleanup removed Git metadata under .GIT')



class ScratchCleanupAcceptanceTests(unittest.TestCase):
    setUp = CleanScratchTests.setUp
    item = CleanScratchTests.item
    write = CleanScratchTests.write
    mark = CleanScratchTests.mark
    plan = CleanScratchTests.plan
    run_cleanup = CleanScratchTests.run_cleanup
    cli = CleanScratchTests.cli

    def command(self, *arguments):
        stream = io.StringIO()
        with patch.object(sys, 'argv', self.cli() + list(arguments)), redirect_stdout(stream), \
             patch.dict(os.environ, CHECKLIST_TRASH_DIR=str(self.trash)), \
             patch.object(cleanup, 'git_objects', return_value=self.objects), \
             patch.object(cleanup, 'running_paths', return_value=[]), \
             patch.object(cleanup, 'preview_executor',
                          side_effect=lambda _objects, **_options: ThreadPoolExecutor(max_workers=2)):
            code = cleanup.main()
        return code, [json.loads(line) for line in stream.getvalue().splitlines()]

    def test_idle_unmarked_folders_in_both_roots_and_open_files_and_cwd(self):
        scratch, qualification, opened, cwd = (
            self.item('scratch'), self.item('qualification', qualification=True),
            self.item('open-qualification', qualification=True), self.item('cwd'),
        )
        dirty = self.item('git-work')
        subprocess.run(['git', 'init', '-q', str(dirty)], check=True, capture_output=True)
        for folder in (scratch, qualification, opened, cwd, dirty):
            self.write(folder, 'unique work.txt', folder.name.encode())
        self.now = time.time() + 6 * 86400
        status, rows = self.run_cleanup()
        self.assertEqual(status, 0)
        self.assertTrue(all(not row['eligible_paths'] for row in rows))
        self.assertTrue(all(abs(row['age_seconds'] - 6 * 86400) < 60 for row in rows))

        self.now += 2 * 86400
        with (opened / 'unique work.txt').open('rb') as file:
            status, rows = self.run_cleanup(apply=True, process_reader=lambda: [Path(file.name), cwd])
        self.assertEqual(status, 0)
        moves = {Path(row['source']): row for row in rows if row['action'] == 'trash_move'}
        self.assertEqual(set(moves), {scratch, qualification})
        for source, receipt in moves.items():
            self.assertIn('idle for at least 7 days', receipt['reason'])
            self.assertFalse(source.exists())
            self.assertEqual((Path(receipt['trash']) / 'unique work.txt').read_text(), source.name)
        retained = {Path(row['path']): row['reason'] for row in rows if row['action'] == 'preview'}
        self.assertIn('running process', retained[opened])
        self.assertIn('running process', retained[cwd])
        self.assertIn('uncommitted Git work', retained[dirty])

    def native_process_holder(self, resources, files=(), *, cwd=None):
        # Pass filenames through stdin so the command-line path fallback
        # cannot mask an lsof matching error.
        program = """
from contextlib import ExitStack
import json, select, sys
with ExitStack() as opened:
    for path in json.loads(sys.stdin.readline()):
        opened.enter_context(open(path, 'rb'))
    print('ready', flush=True)
    select.select([sys.stdin], [], [], 90)
"""
        holder = resources.enter_context(subprocess.Popen(
            [sys.executable, '-B', '-c', program], cwd=cwd, stdin=subprocess.PIPE,
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True))
        resources.callback(holder.terminate)
        holder.stdin.write(json.dumps(list(map(os.fspath, files))) + '\n')
        holder.stdin.flush()
        self.assertTrue(select.select([holder.stdout], [], [], 10)[0], 'holder did not become ready')
        self.assertEqual(holder.stdout.readline().strip(), 'ready')
        return holder

    def assert_native_process_identities_hold(self, suffixes):
        opened = {self.item(f'open {name}') for name in suffixes}
        current = {self.item(f'cwd {name}') for name in suffixes}
        control = self.item('idle with space')
        for folder in opened | current | {control}:
            self.write(folder, 'payload', b'only copy')
        self.now = time.time() + 8 * 86400
        with ExitStack() as resources:
            holders = [self.native_process_holder(resources, [folder / 'payload' for folder in opened])]
            holders.extend(self.native_process_holder(resources, cwd=folder) for folder in current)
            code, rows = self.run_cleanup(apply=True, process_reader=cleanup.running_paths)
            self.assertEqual(code, 0, rows)
            self.assertTrue(all(holder.poll() is None for holder in holders))
            moves = {Path(row['source']): row for row in rows if row.get('action') == 'trash_move'}
            self.assertEqual(set(moves), {control}, rows)
            self.assertEqual((Path(moves[control]['trash']) / 'payload').read_bytes(), b'only copy')
            retained = {Path(row['path']): row['reason'] for row in rows if row['action'] == 'preview'}
            for folder in opened | current:
                self.assertIn('running process', retained[folder])
                self.assertEqual((folder / 'payload').read_bytes(), b'only copy')

    def test_native_process_identities_hold_escaped_workspaces_and_move_idle_control(self):
        # These spellings are legal on APFS and exercise what lsof changes,
        # plus an ordinary space that needs no escaping.
        self.assert_native_process_identities_hold(('line\nbreak', 'tab\tstop', 'back\\slash', 'with space'))

    def test_native_process_identities_hold_non_utf8_workspaces_if_supported(self):
        invalid_name = os.fsdecode(b'invalid-\xff')
        try:
            (self.root / invalid_name).mkdir()
        except OSError as error:
            if error.errno != errno.EILSEQ:
                raise
            self.skipTest('this APFS volume refuses non-UTF-8 names (EILSEQ)')
        self.assert_native_process_identities_hold((invalid_name,))

    def test_native_process_identities_hold_when_use_begins_under_staged_name(self):
        for use in ('open', 'cwd'):
            with self.subTest(use=use), ExitStack() as resources:
                folder = self.item(f'{use}\nworker')
                payload = self.write(folder, 'payload', b'only copy')
                self.now = time.time() + 8 * 86400
                stage = cleanup.ScratchTrash.stage
                holders = []

                def start_using_staged(trash, path):
                    staged = stage(trash, path)
                    if path == folder:
                        if use == 'open':
                            holders.append(self.native_process_holder(resources, [staged / payload.name]))
                        else:
                            holders.append(self.native_process_holder(resources, cwd=staged))
                    return staged

                with patch.object(cleanup.ScratchTrash, 'stage', new=start_using_staged):
                    code, rows = self.run_cleanup(apply=True, process_reader=cleanup.running_paths)
                holder, = holders
                self.assertIsNone(holder.poll())
                self.assertEqual(code, 1, rows)
                self.assertFalse(any(row.get('action') == 'trash_move' for row in rows), rows)
                self.assertEqual(payload.read_bytes(), b'only copy')
                self.assertTrue(any('running process' in row.get('reason', '') for row in rows), rows)
                folder.rename(self.root / ('held-' + use))

    def test_preview_and_release_done_report_large_unmarked_folders_with_command(self):
        scratch = self.item('folder with spaces')
        qualify = self.item('unmarked run', qualification=True)
        foreign = self.item('foreign', session='other')
        for folder in (scratch, qualify, foreign):
            with (folder / 'large').open('wb') as stream:
                stream.truncate(cleanup.LARGE_FOLDER_BYTES + 1)
        before = {folder: cleanup.inventory(folder) for folder in (scratch, qualify, foreign)}
        with patch.object(cleanup, 'cli_status_reader', return_value=lambda keys: {}):
            for mode in ('--preview', '--release-done'):
                with self.subTest(mode=mode):
                    code, rows = self.command(mode)
                    self.assertEqual(code, 0)
                    found = {Path(row['path']): row for row in rows if 'mark_command' in row}
                    self.assertEqual(set(found), {scratch, qualify})
                    for path, row in found.items():
                        self.assertEqual(row['total_bytes'], cleanup.LARGE_FOLDER_BYTES + 1)
                        self.assertGreaterEqual(row['age_seconds'], 0)
                        self.assertIn('--mark ' + cleanup.shlex.quote(str(path)), row['mark_command'])
                        self.assertIn('--session-id session', row['mark_command'])
                        self.assertIn('--ticket "${CHECKLIST_TICKET:', row['mark_command'])
        self.assertEqual({folder: cleanup.inventory(folder) for folder in before}, before)

    def test_c11_corrupt_journal_still_reports_large_unmarked_folders(self):
        worker = self.item('large unmarked worker')
        with (worker / 'large').open('wb') as stream:
            stream.truncate(cleanup.LARGE_FOLDER_BYTES + 1)
        journal = cleanup.stage_records_path()
        damaged = b'{"incomplete":'
        journal.write_bytes(damaged)

        with patch.object(cleanup, 'cli_status_reader', return_value=lambda keys: {}):
            for mode, expected_status in (('--preview', 1), ('--release-done', 0)):
                with self.subTest(mode=mode):
                    code, rows = self.command(mode)
                    self.assertEqual(code, expected_status)
                    row, = (row for row in rows if row['action'] == 'unmarked_folder')
                    self.assertEqual(row['path'], str(worker))
                    self.assertEqual(row['total_bytes'], cleanup.LARGE_FOLDER_BYTES + 1)
                    self.assertGreaterEqual(row['age_seconds'], 0)
                    self.assertIn('--mark ' + cleanup.shlex.quote(str(worker)), row['mark_command'])
                    self.assertIn('--session-id session', row['mark_command'])
                    self.assertIn('incomplete final append', row['reason'])

        with patch.object(cleanup, 'background_sizes',
                          return_value=lambda paths: dict.fromkeys(paths, cleanup.LARGE_FOLDER_BYTES + 1)):
            observed = cleanup.session_storage(self.sessions, 'session')
        self.assertFalse(observed['complete'], observed)
        self.assertIn('incomplete final append', observed['reason'])
        self.assertEqual([row['path'] for row in observed['folders']], [str(worker)])
        self.assertEqual(journal.read_bytes(), damaged)
        self.assertTrue((worker / 'large').is_file())
        self.assertEqual(list(self.trash.iterdir()), [])

    def test_mark_refuses_over_budget_and_records_override(self):
        held = []
        for i in range(11):
            folder = self.item(f'held-{i:02d}')
            self.write(folder, 'work', os.urandom((i + 1) * 8192))
            self.mark(folder)
            held.append(folder)
        new = self.item('new')
        arguments = ['--mark', str(new), '--purpose', 'work', '--ticket', 'CL-537', '--budget-gb', '0']
        status, rows = self.command(*arguments)
        self.assertEqual(status, 1)
        refusal, = rows
        self.assertEqual(refusal['code'], 'OVER_BUDGET')
        self.assertEqual([row['path'] for row in refusal['retained']], list(map(str, reversed(held[1:]))))
        self.assertTrue(all('persistent workspace marker' in row['reason'] for row in refusal['retained']))
        self.assertIsNone(cleanup.read_marker(new))
        status, rows = self.command(*arguments, '--allow-over-budget', '--reason', 'urgent verification')
        self.assertEqual(status, 0)
        self.assertEqual(cleanup.read_marker(new)['over_budget_reason'], 'urgent verification')
        self.assertEqual(rows[0]['over_budget_reason'], 'urgent verification')

    def test_budget_refusal_retains_rows_when_rollback_identity_is_ambiguous(self):
        folder = self.item('held')
        self.write(folder, 'payload', os.urandom(8192))
        self.mark(folder)
        target = self.item('new')
        with patch.object(cleanup, 'installation_observation',
                          side_effect=ValueError('previous installed identity unavailable')):
            status, rows = self.command('--mark', str(target), '--purpose', 'work',
                                        '--ticket', 'CL-537', '--budget-gb', '0')
        self.assertEqual(status, 1)
        self.assertEqual(rows[0]['code'], 'OVER_BUDGET')
        held, = [row for row in rows[0]['retained'] if row['path'] == str(folder)]
        self.assertIn('persistent workspace marker', held['reason'])

    def test_shared_round_reports_large_cache_evidence_and_direct_marked_worker(self):
        root = self.item('round')
        cache = self.write(root, '.build/cache', os.urandom(8192)).parent
        evidence = self.write(root, 'evidence/report', os.urandom(8192)).parent
        worker = self.write(root, 'tmp/work', os.urandom(8192)).parent
        self.mark(worker)
        self.assertIn(worker, cleanup.ticket_roots(self.sessions, self.qualification, 'session'))
        self.assertEqual(list(cleanup.candidates(self.sessions, self.qualification, 'session')),
                         [(worker, 'session')])
        with patch.object(cleanup, 'LARGE_FOLDER_BYTES', 1024):
            result = cleanup.session_storage(self.sessions, 'session')
        rows = {Path(row['path']): row for row in result['folders']}
        self.assertEqual(set(rows), {root, cache, evidence, worker})
        self.assertIn('shared round cache or evidence', rows[evidence]['reason'])

    def test_stage_workspace_retains_lane_and_ordinary_worker_retires_lane_and_debug_copies(self):
        stage = self.item('stage')
        ordinary = self.item('worker')
        binding = fixture_ticket_binding(['CL-537'])
        code, _ = self.command('--mark', str(stage), '--purpose', 'release build',
                               '--ticket', 'CL-537', '--project-id', binding['project_id'],
                               '--ticket-id', 'CL-537=' + binding['tickets']['CL-537'], '--stage')
        self.assertEqual(code, 0)
        self.assertIs(cleanup.read_marker(stage)['stage'], True)
        for folder in (stage, ordinary):
            self.write(folder, 'src/.local/build/capture/artifact')
            self.write(folder, '.build/artifact')
            self.write(folder, 'src/.build/artifact')
            self.write(folder, 'ongoing-notes.md', b'unique notes')
        self.mark(stage, release=True)
        code, rows = self.run_cleanup()
        self.assertEqual(code, 0)
        rows = {Path(row['path']): row for row in rows}
        self.assertEqual(rows[stage]['eligible_paths'], [str(stage / 'src/.build')])
        self.assertEqual(set(rows[ordinary]['eligible_paths']),
                         {str(ordinary / part) for part in ('.build', 'src/.build', 'src/.local/build')})
        self.assertIn('rebuildable release lane outside a stage workspace', rows[ordinary]['reasons'])
        code, rows = self.run_cleanup(apply=True, ticket_status_reader=fixture_ticket_status({'CL-537': 'done'}))
        self.assertEqual(code, 0, rows)
        self.assertTrue((stage / 'src/.local/build/capture/artifact').is_file())
        self.assertTrue((stage / '.build/artifact').is_file())
        self.assertFalse((stage / 'src/.build').exists())
        self.assertFalse((ordinary / 'src/.local/build').exists())
        self.assertLessEqual(sum((ordinary / part).exists() for part in ('.build', 'src/.build')), 1)
        self.assertTrue((ordinary / 'ongoing-notes.md').is_file())

    def test_trash_permission_failure_settles_with_receipt_without_opening_destination(self):
        # Both behaviors occur under macOS privacy restrictions. Test the
        # directory fsync failure with and without a readable destination stat.
        for hide_destination in (False, True):
            with self.subTest(hide_destination=hide_destination):
                folder = self.item(f'released-{hide_destination}')
                self.write(folder, 'payload')
                self.mark(folder, release=True)
                folder.chmod(0o555)
                sync, stamp = cleanup.sync_directory, cleanup.path_stamp
                open_real = os.open

                def sync_source(path):
                    if path == self.trash:
                        raise PermissionError(errno.EPERM, 'synthetic Trash open refusal', str(path))
                    return sync(path)

                def privacy_stat(path, **options):
                    if hide_destination and Path(path).parent == self.trash:
                        raise PermissionError(errno.EPERM, 'synthetic Trash stat refusal', str(path))
                    return stamp(path, **options)

                def privacy_open(path, *args, **kwargs):
                    if Path(path).parent == self.trash:
                        raise PermissionError(errno.EPERM, 'synthetic Trash reopen refusal', str(path))
                    return open_real(path, *args, **kwargs)

                with patch.dict(os.environ, CHECKLIST_TRASH_DIR=str(self.trash)), \
                     patch.object(cleanup, 'sync_directory', side_effect=sync_source), \
                     patch.object(cleanup, 'path_stamp', side_effect=privacy_stat), \
                     patch.object(os, 'open', side_effect=privacy_open):
                    code, rows = self.run_cleanup(apply=True)
                    self.assertEqual(code, 0)
                    move, = (row for row in rows if row['action'] == 'trash_move')
                    self.assertEqual(move['durability'], 'unsynced')
                    self.assertFalse(any(row['action'] == 'kept_error' for row in rows))
                    self.assertFalse(folder.exists())
                    self.assertEqual(cleanup.read_stage_records(), {})
                    code, rows = self.run_cleanup()
                    self.assertEqual(code, 0)
                    self.assertFalse(any('recovery_path' in row for row in rows))
                    usage = cleanup.trash_usage()
                    field = 'trash_unverified_bytes' if hide_destination else 'trash_bytes'
                    self.assertGreater(usage[field], 0)
                    if hide_destination:
                        self.assertIsNone(usage['trash_bytes'])
                        self.assertEqual(usage['trash_verified_bytes'], 0)
                        self.assertEqual(usage['trash_coverage']['status'], 'incomplete')
                self.assertEqual((Path(move['trash']) / 'payload').read_bytes(), b'generated')
                self.assertEqual(stat.S_IMODE(Path(move['trash']).stat().st_mode), 0o555)

    def test_process_snapshot_ignores_only_internal_move_descriptors(self):
        folder = self.item('fixture')
        opened = folder / 'real-open'
        output = (f'p{os.getpid()}\0\nf4\0D0x100000e\0i10\0n{folder / "mode-fd"}\0\n'
                  f'fcwd\0D0x100000e\0i11\0n{folder}\0\nf5\0D0x100000e\0i12\0n{opened}\0\n'
                  f'p{os.getpid() + 1}\0\nf4\0D0x100000e\0i13\0n{folder / "other-pid"}\0\n').encode()
        with patch.object(cleanup.subprocess, 'run',
                          return_value=subprocess.CompletedProcess([], 0, output, '')), \
             patch.object(cleanup.subprocess, 'check_output', return_value=''):
            paths = cleanup.running_paths(ignore_fds=[4])
        self.assertEqual(set(paths), {folder, opened, folder / 'other-pid'})
        self.assertEqual(paths.identities, {(0x100000E, 11), (0x100000E, 12), (0x100000E, 13)})

    def test_deadline_after_staging_rolls_back_and_settles(self):
        folder = self.item('released')
        self.write(folder, 'payload')
        self.mark(folder, release=True)
        stage = cleanup.ScratchTrash.stage
        expires = False

        def expire_after_stage(trash, path):
            nonlocal expires
            staged = stage(trash, path)
            expires = True
            return staged

        with patch.object(cleanup.ScratchTrash, 'stage', new=expire_after_stage), \
             patch.object(cleanup, 'apply_timed_out', side_effect=lambda _: expires):
            code, rows = self.run_cleanup(apply=True, deadline=1)
        self.assertEqual(code, cleanup.APPLY_TIMED_OUT)
        self.assertEqual((folder / 'payload').read_bytes(), b'generated')
        self.assertEqual(list(self.trash.iterdir()), [])
        self.assertEqual(cleanup.read_stage_records(), {})
        self.assertIn('reached its time limit', rows[-1]['reason'])

    def test_clean_git_worktree_release_ignores_generated_marker_but_keeps_work(self):
        clean = self.item('clean')
        dirty = self.item('dirty')
        for folder in (clean, dirty):
            subprocess.run(['git', 'init', '-q', str(folder)], check=True, capture_output=True)
            self.mark(folder, release=True)
        self.write(dirty, 'work.txt', b'new content')
        with patch.dict(os.environ, GIT_DIR=str(clean / '.git'), GIT_WORK_TREE=str(clean)):
            code, rows = self.run_cleanup(apply=True)
        self.assertEqual(code, 0)
        self.assertFalse(clean.exists())
        self.assertEqual((dirty / 'work.txt').read_bytes(), b'new content')
        item, = (row for row in rows if row.get('path') == str(dirty))
        self.assertIn('uncommitted Git work', item['reason'])

    def test_copied_release_lane_does_not_claim_previous_round_but_real_copies_do(self):
        current = self.root / 'Applications/Checklist.app/Contents/Resources/build-info.json'
        previous = self.root / 'Applications/.Checklist-previous-20261129T120000Z-1.app/Contents/Resources/build-info.json'
        worker = self.item('wP522')
        previous_id, _, _ = capture_pair(self, worker, b'previous installed source')
        capture_pair(self, worker, b'another copied capture')
        self.write(current.parent, current.name, json.dumps({'source_fingerprint': self.fingerprint}).encode())
        self.write(previous.parent, previous.name, json.dumps({'source_fingerprint': previous_id}).encode())
        self.installed = current
        self.mark(worker, release=True)
        qualified = self.item('qual-previous', qualification=True)
        cleanup.mark_qualification(qualified, previous_id, 'previous installed round')
        self.mark(qualified, release=True)
        stage = self.item('stage-previous')
        self.write(stage, 'src/.local/build/receipt/build-info.json',
                   json.dumps({'source_fingerprint': previous_id}).encode())
        cleanup.write_marker(stage, 'session', 'stage workspace', stage=True)
        self.mark(stage, release=True)
        code, rows = self.run_cleanup(apply=True)
        self.assertEqual(code, 0)
        self.assertFalse(worker.exists())
        self.assertEqual([row['source'] for row in rows if row['action'] == 'trash_move'], [str(worker)])
        for folder in (qualified, stage):
            self.assertTrue(folder.exists())
            reason = next(row['reason'] for row in rows if row.get('path') == str(folder))
            self.assertIn('previous installed round', reason)

    def test_released_workers_with_exact_fixture_layouts_move_but_recorded_stage_holds(self):
        fixtures = {
            'chk528': 'fx-stripped/checklist-clean-scratch-test-kvrnqpo1/trash/.src-' +
                      '1' * 32 + '.checklist-retiring-' + '2' * 32,
            'wP513': 'release-probe-fixtures/CL-523',
            'wV524b': ('review-V524c/fixtures/checklist-V524b-tgsk9_5z/'
                       'sessions/Fixture-Checklist/fixture-foreign/scratchpad/unreleased'),
            'wV524l': ('review-V524l/V524d/tmp/checklist-v524d-ej2ngicb/acceptance/'
                       'sessions/-Users-Fixture-Checklist/fixture-session/scratchpad/ordinary-round/open-ticket'),
        }
        roots = []
        for name, path in fixtures.items():
            folder = self.item(name)
            payload = self.write(folder, path + '/payload')
            if name != 'chk528':
                owner = 'fixture-foreign' if name == 'wV524b' else 'fixture-session'
                payload.with_name(cleanup.WORKSPACE_MARKER).write_text(json.dumps(
                    {'version': 1, 'session_id': owner, 'purpose': 'test', 'released': False}))
            self.mark(folder, release=True)
            roots.append(folder)
        real = self.item('recorded-stage')
        payload = self.write(real, 'fixtures/trash/generated')
        self.mark(real, release=True)
        with patch.dict(os.environ, CHECKLIST_TRASH_DIR=str(self.trash)):
            staged = cleanup.ScratchTrash().stage(payload)
            code, rows = self.run_cleanup(apply=True)
        self.assertEqual(code, 0)
        self.assertEqual({Path(row['source']) for row in rows if row['action'] == 'trash_move'}, set(roots))
        held, = (row for row in rows if row.get('path') == str(real))
        self.assertEqual(held['recovery_path'], str(staged))
        self.assertEqual(held['recovery_provenance'], 'recorded')
        self.assertTrue(staged.exists())



class WorkspaceProvenanceTests(unittest.TestCase):
    setUp = CleanScratchTests.setUp
    item = CleanScratchTests.item
    write = CleanScratchTests.write
    mark = CleanScratchTests.mark
    run_cleanup = CleanScratchTests.run_cleanup

    def test_b3_held_nested_registration_in_tmp_keeps_released_parent(self):
        workers = (
            self.item('released-worker'),
            self.item('released-qualification', qualification=True),
        )
        for worker in workers:
            entry = self.write(worker, 'qa/tmp/open-ticket/edit.txt', b'uncommitted evidence')
            cleanup.write_marker(entry.parent, 'session', 'open ticket', tickets=['CL-71'])
            self.mark(worker, release=True)

        code, rows = self.run_cleanup(apply=True)

        self.assertEqual(code, 0)
        self.assertEqual([row for row in rows if row['action'] == 'trash_move'], [])
        for worker in workers:
            self.assertEqual((worker / 'qa/tmp/open-ticket/edit.txt').read_bytes(), b'uncommitted evidence')
            row = next(row for row in rows if row.get('path') == str(worker))
            self.assertIn('persistent workspace marker', row['reason'])
        self.assertEqual(list(self.trash.iterdir()), [])

    def test_c2_observed_held_workspace_copy_in_tmp_keeps_unique_edits(self):
        original = self.item('held-sibling')
        original_payload = self.write(original, 'src/Sources/Edited.swift', b'original version')
        self.mark(original)
        worker = self.item('released-worker')
        copy = worker / 'qa/tmp/investigation'
        copy.parent.mkdir(parents=True)
        shutil.copytree(original, copy)
        original_marker = original / cleanup.WORKSPACE_MARKER
        copy_marker = copy / cleanup.WORKSPACE_MARKER
        copy_payload = self.write(copy, 'src/Sources/Edited.swift', b'only copy of the edit')
        self.assertNotEqual(cleanup.workspace_identity(original), cleanup.workspace_identity(copy))
        self.assertFalse((copy / 'src/.git').exists())
        self.mark(worker, release=True)

        code, rows = self.run_cleanup(apply=True)

        self.assertEqual(code, 0, rows)
        self.assertFalse(any(row['action'] == 'trash_move' for row in rows), rows)
        self.assertEqual(copy_payload.read_bytes(), b'only copy of the edit')
        self.assertEqual(original_payload.read_bytes(), b'original version')
        self.assertEqual(original_marker.read_bytes(), copy_marker.read_bytes())
        self.assertEqual(list(self.trash.iterdir()), [])
        held = next(row for row in rows if row.get('path') == str(worker))
        self.assertIn('persistent workspace marker', held['reason'])

    def test_c2_synthetic_marker_layout_holds_when_its_owner_exists_on_a_spare_host(self):
        worker = self.item('released-worker')
        nested = ('qa/fixtures/checklist-V524b-tgsk9_5z/sessions/Fixture-Checklist/'
                  'fixture-foreign/scratchpad/unreleased')
        payload = self.write(worker, f'{nested}/payload', b'only copy of the edit')
        self.write(worker, f'{nested}/{cleanup.WORKSPACE_MARKER}', json.dumps({
            'version': 1, 'session_id': 'fixture-foreign', 'purpose': 'test', 'released': False,
        }).encode())
        self.item('hosted-worker', host='spare-proof', session='fixture-foreign')
        self.mark(worker, release=True)

        code, rows = self.run_cleanup(apply=True)

        self.assertEqual(code, 0, rows)
        self.assertFalse(any(row['action'] == 'trash_move' for row in rows), rows)
        self.assertEqual(payload.read_bytes(), b'only copy of the edit')
        held = next(row for row in rows if row.get('path') == str(worker))
        self.assertIn('persistent workspace marker', held['reason'])

    def test_b3_ambiguous_legacy_nested_scratch_owner_still_holds(self):
        worker = self.item('released-worker')
        self.mark(worker, release=True)
        nested = 'qa/tmp/sessions/-Users-Checklist/secondary-session/scratchpad/open-ticket'
        legacy = self.write(worker, f'{nested}/{cleanup.WORKSPACE_MARKER}', json.dumps({
            'version': 1, 'session_id': 'secondary-session', 'purpose': 'open ticket',
            'tickets': ['CL-71'], 'released': False,
        }).encode())

        code, rows = self.run_cleanup(apply=True)

        self.assertEqual(code, 0)
        self.assertTrue(legacy.is_file(), rows)
        self.assertIn('persistent workspace marker', rows[-1]['reason'])
        self.assertFalse(any(row['action'] == 'trash_move' for row in rows))

    def test_r2_released_workers_keep_transferred_legacy_held_markers(self):
        retained = {}
        for qualified in (True, False):
            name = 'qualification-in-progress' if qualified else 'workspace-in-progress'
            original = self.item(name, qualification=True)
            payload = self.write(original, 'evidence/only-copy.txt', b'open workspace evidence')
            marker = {'version': 1, 'purpose': 'held workspace', 'session_id': 'other-session',
                      'released': False}
            if qualified:
                marker.update(purpose='held qualification for CL-51', tickets=['CL-51'],
                              source_fingerprint=self.fingerprint)
            self.write(original, cleanup.WORKSPACE_MARKER, json.dumps(marker).encode())
            worker = self.item('released-' + name)
            fixture_dir = worker / ('release-probe-fixtures' if qualified else 'tmp')
            fixture_dir.mkdir()
            nested = fixture_dir / original.name
            original.rename(nested)
            self.mark(worker, release=True)
            self.assertEqual(cleanup.read_marker(nested), marker)
            retained[worker] = nested / payload.relative_to(original)

        code, rows = self.run_cleanup(apply=True)

        self.assertEqual(code, 0, rows)
        self.assertFalse(any(row['action'] == 'trash_move' for row in rows), rows)
        for worker, payload in retained.items():
            with self.subTest(worker=worker.name):
                self.assertEqual(payload.read_bytes(), b'open workspace evidence')
                row = next(row for row in rows if row.get('path') == str(worker))
                self.assertIn('persistent workspace marker', row['reason'])
        self.assertEqual(list(self.trash.iterdir()), [])

    def test_r3_only_complete_install_and_rollback_capture_survives_bad_counterpart_source(self):
        workers = [self.item('current-worker'), self.item('rollback-worker')]
        for worker in workers:
            self.mark(worker, release=True)
        current, original, local = capture_pair(self, workers[0], b'current source', stage=True)
        previous, rollback, previous_local = capture_pair(self, workers[1], b'rollback source', stage=True)
        self.installed = self.write(self.root, 'Applications/Checklist.app/Contents/Resources/build-info.json',
                                    json.dumps({'source_fingerprint': current}).encode())
        self.write(self.root, 'Applications/.Checklist-previous-20261129T120000Z-1.app/'
                              'Contents/Resources/build-info.json',
                   json.dumps({'source_fingerprint': previous}).encode())
        self.write(original, 'source/Sources/File.swift', b'corrupted copy')
        (rollback / 'source/Sources/File.swift').rename(self.root / 'withdrawn-source.swift')

        code, rows = self.run_cleanup(apply=True)

        self.assertEqual(code, 0, rows)
        self.assertTrue(local.is_dir(), 'the only intact installed capture was moved')
        self.assertTrue(previous_local.is_dir(), 'the only intact rollback capture was moved')
        self.assertFalse(any(row['action'] == 'trash_move' for row in rows))
        self.assertIn('latest installed round', rows[0]['reason'])
        self.assertIn('previous installed round', rows[1]['reason'])

    def test_r3_rechecks_captured_source_after_worker_is_staged(self):
        worker = self.item('counterpart-modified-after-staging')
        self.mark(worker, release=True)
        fingerprint, original, local = capture_pair(self, worker)
        self.installed.write_text(json.dumps({'source_fingerprint': fingerprint}))
        stage = cleanup.ScratchTrash.stage

        def alter_after_stage(trash, source):
            staged = stage(trash, source)
            self.write(original, 'source/Sources/File.swift', b'corrupt now')
            return staged

        with patch.object(cleanup.ScratchTrash, 'stage', new=alter_after_stage):
            code, rows = self.run_cleanup(apply=True)

        self.assertEqual(code, 1, rows)
        self.assertTrue(local.is_dir(), 'the final gate missed a change to the retained source')
        self.assertFalse(any(row['action'] == 'trash_move' for row in rows))

    def test_r3_incomplete_bundle_resources_keep_the_only_verified_stage(self):
        worker = self.item('counterpart-missing-bundle-icon')
        self.mark(worker, release=True)
        fingerprint, original, local = capture_pair(self, worker, stage=True)
        self.installed.write_text(json.dumps({'source_fingerprint': fingerprint}))
        (original / 'Checklist.app/Contents/Resources/AppIcon.icns').rename(self.root / 'withdrawn-icon')

        code, rows = self.run_cleanup(apply=True)

        self.assertEqual(code, 0, rows)
        self.assertTrue(local.is_dir(), 'the only stage with the required bundle icon moved')
        self.assertFalse(any(row['action'] == 'trash_move' for row in rows))

    @unittest.skipUnless(sys.platform == 'darwin', 'native signed macOS stage fixtures')
    def test_c4_generated_signed_stage_protection_matrix(self):
        cases = ('LaunchAgents missing', 'receipt predates stage change', 'worker-only resource')
        cells = [(identity, case) for identity in ('latest installed round', 'previous installed round')
                 for case in cases]
        for index, (identity, case) in enumerate(cells):
            with self.subTest(identity=identity, case=case):
                worker = self.item(f'signed-stage-{index}')
                self.mark(worker, release=True)
                fingerprint, retained, local = capture_pair(self, worker, worker.name.encode(), stage=True)
                # The retained bundle is still validly signed. Its signature can
                # authenticate its reduced contents without proving completeness.
                agents = 'Checklist.app/Contents/Library/LaunchAgents'
                resource = 'Checklist.app/Contents/Resources/WorkerOnly.bundle/payload.txt'
                if case == 'LaunchAgents missing':
                    (retained / agents).rename(self.root / f'withdrawn-agents-{index}')
                if case == 'worker-only resource':
                    self.write(local, resource, b'only staged resource copy')
                sign_fixture_stage(retained)
                sign_fixture_stage(local)
                manifest = json.loads((retained / 'capture-manifest.json').read_text())
                prior = write_stage_receipt(self, retained, manifest)
                current = write_stage_receipt(self, local, manifest)
                if case == 'receipt predates stage change':
                    # Metadata can change without invalidating the signature.
                    # Leave the receipt bytes and mtime in place.
                    binary = retained / 'Checklist.app/Contents/MacOS/ChecklistService'
                    before = binary.stat()
                    os.utime(binary, ns=(before.st_atime_ns, prior.stat().st_mtime_ns + 1000000))
                else:
                    # Simulate an interruption between bundle and receipt publication.
                    self.assertNotEqual(json.loads(prior.read_bytes())['binary_sha256'],
                                        json.loads(current.read_bytes())['binary_sha256'])
                    current.write_bytes(prior.read_bytes())
                info = json.dumps({'source_fingerprint': fingerprint}).encode()
                if identity.startswith('latest'):
                    self.installed.write_bytes(info)
                else:
                    self.installed = self.write(self.root, 'Applications/Checklist.app/Contents/Resources/build-info.json',
                                                json.dumps({'source_fingerprint': self.fingerprint}).encode())
                    self.write(self.root, 'Applications/.Checklist-previous-20261129T120000Z-1.app/'
                               'Contents/Resources/build-info.json', info)

                code, rows = self.run_cleanup(apply=True)

                self.assertEqual(code, 0, rows)
                moves = [row for row in rows if row['action'] == 'trash_move' and row['source'] == str(worker)]
                protected = resource if case == 'worker-only resource' else agents + '/org.checklist.service.plist'
                self.assertTrue((local / protected).is_file(), moves)
                self.assertEqual(moves, [])
                self.assertTrue(any(identity in row.get('reason', '') and row.get('path') == str(worker)
                                    for row in rows), rows)

    @unittest.skipUnless(sys.platform == 'darwin', 'native signed macOS stage fixtures')
    def test_c4_fresh_signed_counterpart_covers_worker_after_stage_publication(self):
        worker = self.item('complete-signed-copy')
        self.mark(worker, release=True)
        fingerprint, retained, local = capture_pair(self, worker, stage=True)
        manifest = json.loads((retained / 'capture-manifest.json').read_text())
        for capture in (retained, local):
            sign_fixture_stage(capture)
        bundle = retained / 'Checklist.app'
        temporary = bundle.rename(self.root / 'incoming-stage.app')
        for capture in (retained, local):
            # The app is still named by its temporary assembly path when the
            # installer verifies it. Record the receipt bytes before publication.
            app = temporary if capture == retained else capture / 'Checklist.app'
            write_stage_receipt(self, capture, manifest, bundle=app)
        temporary.rename(bundle)
        self.installed.write_text(json.dumps({'source_fingerprint': fingerprint}))

        code, rows = self.run_cleanup(apply=True)

        self.assertEqual(code, 0, rows)
        move, = (row for row in rows if row['action'] == 'trash_move')
        self.assertEqual(move['source'], str(worker))
        self.assertGreaterEqual(move['residual_window_ms'], 0)
        self.assertGreaterEqual(move['final_gate_ms'], move['residual_window_ms'])
        print(json.dumps({'fixture': 'signed-stage', 'final_gate_ms': move['final_gate_ms'],
                          'residual_window_ms': move['residual_window_ms']}))
        self.assertFalse(worker.exists())
        self.assertTrue((bundle / 'Contents/Library/LaunchAgents/org.checklist.service.plist').is_file())

    def test_r2_ambiguous_fixture_copy_without_an_observed_original_is_held(self):
        original = self.item('original')
        self.mark(original)
        worker = self.item('released-worker')
        copied = self.write(worker, f'tmp/{cleanup.WORKSPACE_MARKER}',
                            (original / cleanup.WORKSPACE_MARKER).read_bytes())
        original.rename(self.root / 'outside-scratch-collection')
        self.mark(worker, release=True)

        code, rows = self.run_cleanup(apply=True)

        self.assertEqual(code, 0, rows)
        self.assertTrue(copied.is_file(), rows)
        self.assertFalse(any(row['action'] == 'trash_move' for row in rows), rows)
        self.assertIn('persistent workspace marker', rows[-1]['reason'])

    def test_r3_source_and_app_proof_covers_one_observation(self):
        worker = self.item('counterpart-changed-during-signature-check')
        self.mark(worker, release=True)
        fingerprint, original, local = capture_pair(self, worker, stage=True)
        self.installed.write_text(json.dumps({'source_fingerprint': fingerprint}))
        verifications = 0

        def codesign(command, **options):
            self.assertEqual(command[0], '/usr/bin/codesign')
            self.assertEqual(options['timeout'], 20)
            self.assertTrue(Path(command[-1]).is_relative_to(original))
            if '--verify' in command:
                nonlocal verifications
                verifications += 1
                if verifications == 3:
                    self.write(original, 'source/Sources/File.swift', b'changed after the source scan')
            return subprocess.CompletedProcess(command, 0, '', 'TeamIdentifier=not set')

        with patch.object(cleanup.subprocess, 'run', side_effect=codesign):
            code, rows = self.run_cleanup(apply=True)

        self.assertEqual(verifications, 3)
        self.assertTrue(local.is_dir(), 'bundle verification accepted an expired source observation')
        self.assertEqual(code, 1, rows)
        self.assertFalse(any(row['action'] == 'trash_move' for row in rows))

    def test_r3_copied_capture_proof_does_not_cover_an_independent_nested_receipt(self):
        worker = self.item('worker-with-unrelated-qualified-evidence')
        self.mark(worker, release=True)
        copied_id, _, local = capture_pair(self, worker)
        self.assertNotEqual(copied_id, self.fingerprint)
        qualified = self.write(local, 'qualification/build-info.json',
                               json.dumps({'source_fingerprint': self.fingerprint}).encode())

        code, rows = self.run_cleanup(apply=True)

        self.assertEqual(code, 0, rows)
        self.assertTrue(qualified.is_file(), 'proof for one capture hid separate installed evidence')
        self.assertIn('latest installed round', rows[-1]['reason'])
        self.assertFalse(any(row['action'] == 'trash_move' for row in rows))

    def test_r3_valid_staged_counterpart_allows_worker_retirement(self):
        worker = self.item('worker-has-complete-copy')
        self.mark(worker, release=True)
        fingerprint, original, _ = capture_pair(self, worker, stage=True)
        self.installed.write_text(json.dumps({'source_fingerprint': fingerprint}))

        def codesign(command, **options):
            self.assertTrue(Path(command[-1]).is_relative_to(original))
            self.assertEqual(command[0], '/usr/bin/codesign')
            return subprocess.CompletedProcess(command, 0, '', 'TeamIdentifier=not set')

        with patch.object(cleanup.subprocess, 'run', side_effect=codesign) as signature_checks:
            _, rows = self.run_cleanup(apply=True)

        self.assertEqual(signature_checks.call_count, 12)
        self.assertFalse(worker.exists(), rows)
        self.assertTrue(original.is_dir())

    def test_b5_legacy_registered_stage_keeps_checkout_and_release_lane(self):
        stage = self.item('original-staging-workspace')
        self.mark(stage, release=True)
        capture = stage / 'src/.local/build' / self.fingerprint
        self.write(capture, 'capture-manifest.json', json.dumps({
            'schema_version': 1, 'source_fingerprint': self.fingerprint,
            'source_root': str(stage / 'src'),
        }).encode())
        cleanup.write_owner_record(capture, ['CL-71'], 'build', 'verified original stage')
        self.write(capture, 'build-verification.json', json.dumps({
            'source_fingerprint': self.fingerprint, 'captured_source_verified': True,
        }).encode())
        payload = self.write(capture, 'Checklist.app/Contents/Resources/build-info.json',
                             json.dumps({'source_fingerprint': self.fingerprint}).encode())

        code, rows = self.run_cleanup(apply=True)

        self.assertEqual(code, 0)
        self.assertTrue(payload.is_file(), rows)
        row = next(row for row in rows if row.get('path') == str(stage))
        self.assertIn('latest installed round', row['reason'])
        self.assertFalse(any(row['action'] == 'trash_move' for row in rows))

    def test_b5_keeps_stage_when_counterpart_binary_does_not_match_saved_receipt(self):
        worker = self.item('only-complete-stage')
        self.mark(worker, release=True)
        fingerprint, original, local = capture_pair(self, worker, stage=True)
        self.installed.write_text(json.dumps({'source_fingerprint': fingerprint}))
        self.write(original, 'Checklist.app/Contents/MacOS/ChecklistService', b'damaged binary')
        code, rows = self.run_cleanup(apply=True)
        self.assertEqual(code, 0, rows)
        self.assertTrue(local.is_dir(), 'the only complete stage was moved using stale receipt hashes')
        self.assertFalse(any(row['action'] == 'trash_move' for row in rows))

    def test_b5_rechecks_retained_counterpart_after_staging(self):
        worker = self.item('worker-copy')
        self.mark(worker, release=True)
        name, original_capture, copied_capture = capture_pair(self, worker)
        self.installed.write_text(json.dumps({'source_fingerprint': name}))
        original = original_capture / 'capture-manifest.json'
        copied = copied_capture / 'capture-manifest.json'
        manifest = copied.read_bytes()
        stage = cleanup.ScratchTrash.stage

        def withdraw_original_after_stage(trash, source):
            staged = stage(trash, source)
            original.rename(self.root / 'withdrawn-original-manifest')
            return staged

        with patch.object(cleanup.ScratchTrash, 'stage', new=withdraw_original_after_stage):
            code, rows = self.run_cleanup(apply=True)

        self.assertEqual(code, 1)
        self.assertEqual(copied.read_bytes(), manifest)
        self.assertFalse(any(row['action'] == 'trash_move' for row in rows))
        self.assertIn('latest installed round', rows[-1]['reason'])
        self.assertEqual(list(self.trash.iterdir()), [])

    def test_a4_direct_fixture_marker_with_foreign_session_is_a_copy(self):
        worker = self.item('released-worker')
        self.mark(worker, release=True)
        fixture_marker = self.write(worker, f'fixtures/{cleanup.WORKSPACE_MARKER}', json.dumps({
            'version': 1, 'session_id': 'fixture-session', 'purpose': 'copied test', 'released': False,
        }).encode())

        code, rows = self.run_cleanup(apply=True)

        self.assertEqual(code, 0)
        moves = [row for row in rows if row['action'] == 'trash_move']
        self.assertEqual([row['source'] for row in moves], [str(worker)], rows)
        self.assertTrue((Path(moves[0]['trash']) / fixture_marker.relative_to(worker)).is_file())

    def test_a5_lane_pruning_keeps_nonregular_entries(self):
        worker = self.item('unmarked-worker')
        self.write(worker, 'notes.txt', b'user evidence')
        artifact = self.write(worker, 'src/.local/build/cache/artifact')
        link = artifact.with_name('dangling-link')
        link.symlink_to('nonexistent-target')
        fifo = artifact.with_name('fifo')
        os.mkfifo(fifo)

        code, rows = self.run_cleanup(apply=True)

        self.assertEqual(code, 0)
        self.assertFalse(artifact.exists())
        self.assertTrue(link.is_symlink(), rows)
        self.assertTrue(stat_mode_fifo(fifo))
        self.assertIn(str(artifact), [row['source'] for row in rows if row['action'] == 'trash_move'])

def stat_mode_fifo(path):
    import stat
    return stat.S_ISFIFO(path.lstat().st_mode)


if __name__ == '__main__':
    unittest.main()
