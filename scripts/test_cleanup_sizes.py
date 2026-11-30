"""Disjoint cleanup preview sizing; temporary trees and injected readers only."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import redirect_stderr, redirect_stdout
from datetime import datetime, timezone
import io
import itertools
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'script'))
from cleanup_sizes import background_sizes
import retire_old_bundles as bundles
from scripts import test_clean_builds as build_tests
from scripts import test_clean_scratch as scratch_tests


def record_recovery_stage(source, journal):
    if journal == 'scratch':
        return scratch_tests.cleanup.ScratchTrash().stage(source)
    with bundles.TrashReceiptBatch('build', [source]) as ledger:
        return ledger.stage(source)


class BundleTrashSizeTests(unittest.TestCase):
    setUp = scratch_tests.CleanScratchTests.setUp
    write = scratch_tests.CleanScratchTests.write

    def assert_reported_bundle_move(self, mode):
        cleanup = scratch_tests.cleanup
        applications = self.root / 'Applications'
        old = applications / '.Checklist-previous-20260101T000000Z-1.app'
        content = os.urandom(120_000)
        payload = self.write(old, 'Contents/Resources/payload', content)
        self.write(self.trash, 'unrelated', os.urandom(32_000))
        args = ['retire_old_bundles.py', '--applications-root', str(applications)]
        if mode == 'previous':
            args.extend(['--retire-previous', str(old)])
        else:
            args.extend(['--after-install', '--keep', ''])
        output = io.StringIO()
        with patch.dict(os.environ, CHECKLIST_TRASH_DIR=str(self.trash), clear=True), \
             patch.object(sys, 'argv', args), redirect_stdout(output):
            self.assertEqual(cleanup.trash_usage()['trash_bytes'], 0)
            self.assertEqual(bundles.main(), 0, output.getvalue())
            self.assertFalse(old.exists())
            moved, = self.trash.glob('.Checklist-previous-*.app')
            self.assertEqual((moved / payload.relative_to(old)).read_bytes(), content)
            expected = cleanup.du_sizes([moved], strict=True)[moved]
            self.assertGreater(expected, 0)
            report = cleanup.trash_usage()
            self.assertEqual(report['trash_bytes'], expected, report)
            self.assertEqual(report['trash_verified_bytes'], expected, report)
            ledger = bundles.trash_move_ledger_path()
            self.assertEqual(ledger.parent, self.root)
            intent, receipt = [json.loads(line) for line in ledger.read_text().splitlines() if line]
            self.assertEqual((intent['route'], intent['source']), ('bundle', str(old)))
            self.assertEqual((receipt['id'], receipt['destination']), (intent['id'], str(moved)))
            self.assertGreaterEqual(receipt['final_gate_ms'], 0)
            self.assertIn('final_gate_ms=', output.getvalue())
            moved.rename(applications / old.name)
            self.assertEqual(payload.read_bytes(), content)
            self.assertEqual(cleanup.trash_usage()['trash_bytes'], 0)

    def test_standalone_retire_previous_receipt_measures_current_allocation(self):
        self.assert_reported_bundle_move('previous')

    def test_after_install_receipt_measures_current_allocation_without_capture_log(self):
        self.assert_reported_bundle_move('after-install')


class BundleTrashFinalGateTests(unittest.TestCase):
    setUp = scratch_tests.CleanScratchTests.setUp
    write = scratch_tests.CleanScratchTests.write

    def test_bundle_retains_recorded_stage_after_relocation(self):
        cases = itertools.product(('previous', 'after-install'), ('standalone', 'scratch'),
                                  ('parent rename', 'stage rename', 'candidate root'))
        for index, (mode, journal, relocation) in enumerate(cases):
            with self.subTest(mode=mode, journal=journal, relocation=relocation):
                root = self.root / f'identity-case-{index}'
                applications = root / 'Applications'
                bundle = applications / '.Checklist-previous-20260101T000000Z-1.app'
                trash = root / 'trash'
                trash.mkdir(parents=True)
                applications.mkdir()
                if relocation == 'candidate root':
                    source = root / 'original-location' / 'previous'
                    payload = self.write(source, 'Contents/Resources/work', b'unique data')
                else:
                    source = bundle / 'Contents/Resources/original-parent' / 'previous'
                    payload = self.write(source, 'work', b'unique data')
                content = payload.relative_to(source)

                args = ['retire_old_bundles.py', '--applications-root', str(applications)]
                args += (['--retire-previous', str(bundle)] if mode == 'previous'
                         else ['--after-install', '--keep', ''])
                output = io.StringIO()
                with patch.dict(os.environ, CHECKLIST_TRASH_DIR=str(trash)), \
                     patch.object(sys, 'argv', args), redirect_stdout(output), \
                     patch.object(bundles, 'executable_paths', return_value=()), \
                     patch.object(bundles, 'running_paths', return_value=()):
                    staged = record_recovery_stage(source, journal)
                    recorded = staged.stat()
                    if relocation == 'candidate root':
                        moved = staged.rename(bundle)
                    else:
                        new_parent = staged.parent.rename(staged.parent.with_name('new-parent'))
                        moved = new_parent / staged.name
                        if relocation == 'stage rename':
                            moved = moved.rename(new_parent / 'recovered-work')
                    self.assertTrue(os.path.samestat(moved.stat(), recorded))
                    before = moved.relative_to(bundle)
                    status = bundles.main()

                destinations = list(trash.iterdir())
                if destinations:
                    trashed, = destinations
                    removed = trashed / before
                    self.assertTrue(os.path.samestat(removed.stat(), recorded))
                    self.assertEqual((removed / content).read_bytes(), b'unique data')
                self.assertEqual(destinations, [], output.getvalue())
                self.assertEqual(status, 0, output.getvalue())
                self.assertTrue(os.path.samestat(moved.stat(), recorded))
                self.assertEqual((moved / content).read_bytes(), b'unique data')
                self.assertIn('recovery', output.getvalue())

    def test_bundle_route_protection_matrix(self):
        common = {
            'marker': 'workspace marker',
            'recorded stage': 'interrupted Trash move',
            'scratch stage': 'interrupted Trash move',
            'git metadata': 'Git metadata',
            'changed entries': 'bundle changed',
            'executable': 'running process uses this bundle',
            'open file': 'running process uses this bundle',
            'working directory': 'running process uses this bundle',
        }
        after_install = {
            'incoming': 'install can be in progress',
            'retained rollback': 'immediate previous bundle',
            'newer rollback': 'later concurrent install',
        }
        for mode, protections in (('previous', common), ('after-install', common | after_install)):
            for protection, reason in protections.items():
                with self.subTest(mode=mode, protection=protection):
                    self.assert_bundle_protection(mode, protection, reason)

    def assert_bundle_protection(self, mode, protection, reason):
        applications = self.root / mode / protection / 'Applications'
        name = {
            'incoming': '.Checklist-incoming-20260103T000000Z-3.app',
            'newer rollback': '.Checklist-previous-20260103T000000Z-3.app',
        }.get(protection, '.Checklist-previous-20260101T000000Z-1.app')
        bundle = applications / name
        payload = self.write(bundle, 'Contents/MacOS/Checklist', b'bundle stays')
        trash = applications.parent / 'trash'
        trash.mkdir()
        keep = ''
        if protection == 'retained rollback':
            keep = str(bundle)
        elif protection == 'newer rollback':
            rollback = applications / '.Checklist-previous-20260102T000000Z-2.app'
            self.write(rollback, 'Contents/MacOS/Checklist', b'immediate rollback')
            keep = str(rollback)

        if protection == 'marker':
            scratch_tests.cleanup.write_marker(payload.parent, 'owner', 'preserve the marked tree')
        if protection == 'git metadata':
            metadata = self.write(bundle, 'Contents/Resources/workspace/.git', b'gitdir: ../kept-gitdir\n')
            local_work = self.write(metadata.parent, 'local.py', b'uncommitted work')
        open_identity = ()
        if protection in ('open file', 'working directory'):
            opened = payload if protection == 'open file' else payload.parent
            fd = os.open(opened, os.O_RDONLY)
            self.addCleanup(os.close, fd)
            info = os.fstat(fd)
            open_identity = ((info.st_dev, info.st_ino),)
        snapshot = scratch_tests.cleanup.ProcessSnapshot((), open_identity)

        append = bundles.append_trash_move_ledger

        def publish_intent(rows):
            rows = list(rows)
            append(rows)
            if protection == 'changed entries' and any(
                    row['state'] == 'intent' and row['source'] == str(bundle) for row in rows):
                self.write(bundle, 'Contents/Resources/new work', b'unique entry')

        args = ['retire_old_bundles.py', '--applications-root', str(applications)]
        args += ['--retire-previous', str(bundle)] if mode == 'previous' else ['--after-install', '--keep', keep]
        output = io.StringIO()
        with patch.dict(os.environ, CHECKLIST_TRASH_DIR=str(trash)):
            if protection in ('recorded stage', 'scratch stage'):
                child = bundle / 'Contents/Resources/candidate'
                self.write(child, 'work', b'needs recovery')
                if protection == 'scratch stage':
                    staged = scratch_tests.cleanup.ScratchTrash().stage(child)
                else:
                    with bundles.TrashReceiptBatch('bundle', [child]) as ledger:
                        staged = ledger.stage(child)
            with patch.object(sys, 'argv', args), redirect_stdout(output), \
                 patch.object(bundles, 'append_trash_move_ledger', side_effect=publish_intent), \
                 patch.object(bundles, 'executable_paths', return_value=(payload,) if protection == 'executable' else ()), \
                 patch.object(bundles, 'running_paths', return_value=snapshot):
                self.assertEqual(bundles.main(), 0, output.getvalue())
        self.assertEqual(list(trash.iterdir()), [], output.getvalue())
        self.assertEqual(payload.read_bytes(), b'bundle stays')
        self.assertIn(reason, output.getvalue())
        if protection in ('recorded stage', 'scratch stage'):
            self.assertEqual((staged / 'work').read_bytes(), b'needs recovery')
        if protection == 'git metadata':
            self.assertEqual(metadata.read_bytes(), b'gitdir: ../kept-gitdir\n')
            self.assertEqual(local_work.read_bytes(), b'uncommitted work')

    def assert_holds_after_intent(self, mode, mutation):
        applications = self.root / mode / mutation / 'Applications'
        bundle = applications / '.Checklist-previous-20260101T000000Z-1.app'
        payload = self.write(bundle, 'Contents/MacOS/Checklist', b'original bundle')
        parked = applications.parent / 'original-candidate'
        replacement = applications.parent / 'replacement'
        trash = applications.parent / 'trash'
        trash.mkdir()
        if mutation == 'replace':
            self.write(replacement, 'Contents/Resources/work.txt', b'unique protected work')
            scratch_tests.cleanup.write_marker(replacement, 'owner', 'preserve this workspace')
            protected = replacement
        else:
            protected = bundle
        inode = protected.stat().st_ino
        append = bundles.append_trash_move_ledger
        injections = []
        staged_paths = []
        stage_changes = []

        def publish_intent(rows):
            rows = list(rows)
            append(rows)
            intent = next((row for row in rows if row['state'] == 'intent' and row['source'] == str(bundle)), None)
            if intent is None:
                return
            if 'staged' in intent:
                staged_paths.append(Path(intent['staged']))
            if mutation == 'replace':
                bundle.rename(parked)
                replacement.rename(bundle)
            if mutation == 'entry':
                self.write(bundle, 'Contents/Resources/work.txt', b'unique protected work')
            injections.append(bundle.stat().st_ino)

        def running_paths():
            if staged_paths and staged_paths[0].exists() and mutation in ('staged-root', 'republished'):
                destination = staged_paths[0] if mutation == 'staged-root' else bundle
                change = 'Contents/Resources/work.txt' if mutation == 'staged-root' else 'work.txt'
                self.write(destination, change, b'new entry during the final process sample')
                stage_changes.append(destination)
            return (payload,) if mutation == 'running' and injections else ()

        args = ['retire_old_bundles.py', '--applications-root', str(applications)]
        if mode == 'previous':
            args.extend(['--retire-previous', str(bundle)])
        else:
            args.extend(['--after-install', '--keep', ''])
        output = io.StringIO()
        errors = io.StringIO()
        with patch.dict(os.environ, CHECKLIST_TRASH_DIR=str(trash)), \
             patch.object(sys, 'argv', args), redirect_stdout(output), redirect_stderr(errors), \
             patch.object(bundles, 'append_trash_move_ledger', side_effect=publish_intent), \
             patch.object(bundles, 'executable_paths', side_effect=running_paths):
            status = bundles.main()

        self.assertEqual(injections, [inode])
        if mutation == 'republished':
            self.assertEqual(stage_changes, [bundle])
            self.assertEqual((bundle / 'work.txt').read_bytes(), b'new entry during the final process sample')
            staged, = staged_paths
            self.assertEqual((staged / payload.relative_to(bundle)).read_bytes(), b'original bundle')
            self.assertEqual(staged.stat().st_ino, inode)
            self.assertEqual(list(trash.iterdir()), [])
            self.assertEqual(status, 1, output.getvalue())
            self.assertIn(f'Trash stage retained at {staged}', errors.getvalue())
            return
        if mutation == 'replace':
            self.assertEqual((parked / payload.relative_to(bundle)).read_bytes(), b'original bundle')
        self.assertTrue(bundle.exists(), (output.getvalue(), list(trash.iterdir())))
        self.assertEqual(bundle.stat().st_ino, inode)
        if mutation in ('replace', 'entry'):
            self.assertEqual((bundle / 'Contents/Resources/work.txt').read_bytes(), b'unique protected work')
        if mutation == 'staged-root':
            self.assertEqual(stage_changes, staged_paths)
            self.assertEqual((bundle / 'Contents/Resources/work.txt').read_bytes(),
                             b'new entry during the final process sample')
        self.assertEqual(list(trash.iterdir()), [])
        self.assertEqual(status, 0, output.getvalue())
        self.assertIn('kept: ' + str(bundle), output.getvalue())
        reason = 'running process uses this bundle' if mutation == 'running' else 'bundle changed'
        self.assertIn(reason, output.getvalue())

    def test_after_install_rechecks_bundle_after_intent(self):
        for mutation in ('replace', 'entry', 'running'):
            with self.subTest(mutation=mutation):
                self.assert_holds_after_intent('after-install', mutation)

    def test_retire_previous_rechecks_bundle_after_intent(self):
        for mutation in ('replace', 'entry', 'running'):
            with self.subTest(mutation=mutation):
                self.assert_holds_after_intent('previous', mutation)

    def test_post_stage_process_sample_rechecks_original_and_staged_roots(self):
        for mutation in ('staged-root', 'republished'):
            with self.subTest(mutation=mutation):
                self.assert_holds_after_intent('previous', mutation)

    def test_unverified_bundle_destination_omits_candidate_bytes(self):
        for stage_remains in (True, False):
            with self.subTest(stage_remains=stage_remains):
                case = self.root / str(stage_remains)
                bundle = case / '.Checklist-previous-20260101T000000Z-1.app'
                payload = self.write(bundle, 'Contents/Resources/work.txt', b'original data')
                parked = case / 'parked'
                other = case / 'different-bundle'
                self.write(other, 'different.txt', b'unrelated contents')
                destination = self.trash / other.name / str(stage_remains)
                destination.parent.mkdir(exist_ok=True)

                def wrong_result(mover, stage, target):
                    if not stage_remains:
                        stage.rename(parked)
                    other.rename(destination)
                    return destination

                output = io.StringIO()
                receipts = []
                with patch.dict(os.environ, CHECKLIST_TRASH_DIR=str(self.trash)), \
                     patch.object(bundles, 'executable_paths', return_value=()), \
                     patch.object(bundles.TrashMover, 'move', new=wrong_result), \
                     redirect_stdout(output), redirect_stderr(io.StringIO()):
                    status = bundles.retire([bundle], receipt=receipts.append)

                self.assertEqual(status, 1, output.getvalue())
                self.assertEqual((destination / 'different.txt').read_bytes(), b'unrelated contents')
                self.assertIn(str(destination), output.getvalue())
                self.assertIn('Total size moved: 0 bytes', output.getvalue())
                receipt, = receipts
                self.assertEqual(receipt['trash'], str(destination))
                self.assertIsNone(receipt['bytes'])
                self.assertIsNone(receipt['trash_identity'])
                self.assertGreaterEqual(receipt['final_gate_ms'], 0)
                restored = bundle if stage_remains else parked
                self.assertEqual((restored / payload.relative_to(bundle)).read_bytes(), b'original data')

    def test_publication_lock_remains_held_at_the_shared_rename(self):
        publication = bundles.publication
        applications = self.root / 'Applications'
        bundle = applications / '.Checklist-previous-20260101T000000Z-1.app'
        self.write(bundle, 'Contents/MacOS/Checklist', b'bundle')
        moves = []
        rename = bundles.TrashMover.move

        def check_move(mover, source, destination):
            with self.assertRaisesRegex(publication.PublicationBusy, 'rollback bundle retirement'):
                with publication.publication_lock('fixture contender', timeout=0):
                    self.fail('rollback bundle retirement did not hold the publication lock')
            moves.append((source, destination))
            return rename(mover, source, destination)

        args = ['retire_old_bundles.py', '--applications-root', str(applications),
                '--retire-previous', str(bundle)]
        with patch.dict(os.environ, CHECKLIST_TRASH_DIR=str(self.trash)), \
             patch.object(sys, 'argv', args), redirect_stdout(io.StringIO()), \
             patch.object(bundles.TrashMover, 'move', new=check_move):
            self.assertEqual(bundles.main(), 0)
        source, destination = moves[0]
        self.assertEqual(len(moves), 1)
        self.assertTrue(bundles.is_trash_stage(source))
        self.assertFalse(bundle.exists())
        self.assertTrue(destination.is_dir())
        with publication.publication_lock('fixture after retirement', timeout=0):
            pass


_INTERRUPTED_CLEANUP_CHILD = '''
from contextlib import ExitStack
import json
import os
from pathlib import Path
import subprocess
import sys
from unittest.mock import patch

sys.path.insert(0, str(Path.cwd() / 'script'))
import clean_builds as clean
import clean_scratch as cleanup
import retire_old_bundles as bundles
import test_instances as slots

root, source, route, point = json.load(sys.stdin)
root, source = Path(root), Path(source)
native_move = bundles.TrashMover.move
record = bundles.TrashReceiptBatch.record

def interrupt(destination=None):
    print(json.dumps({'destination': str(destination) if destination else None}), flush=True)
    os._exit(77)

def interrupt_before_staging(batch, candidate):
    assert candidate == source, candidate
    if point == 'hard link':
        destination = Path(batch.intents[candidate]['destination'])
        os.link(candidate, destination)
        interrupt(destination)
    interrupt()

def move_and_interrupt(mover, staged, destination):
    if point == 'before Trash':
        interrupt(destination)
    moved = native_move(mover, staged, destination)
    if point == 'replacement':
        moved.rename(root / 'parked')
        moved.mkdir()
        (moved / 'payload').write_bytes(b'replacement entry' * 4096)
    interrupt(moved)

def record_and_interrupt(batch, candidate, destination, *args, **kwargs):
    assert candidate == source, candidate
    record(batch, candidate, destination, *args, **kwargs)
    interrupt(destination)

with ExitStack() as stack:
    stack.enter_context(patch.object(cleanup.publication, 'publication_path',
                                     return_value=root / 'publication.lock'))
    stack.enter_context(patch.object(slots, 'live_root', return_value=root / 'live'))
    if point in ('before stage', 'hard link'):
        stack.enter_context(patch.object(bundles.TrashReceiptBatch, 'stage', interrupt_before_staging))
    elif point == 'after record':
        stack.enter_context(patch.object(bundles.TrashReceiptBatch, 'record', record_and_interrupt))
    else:
        stack.enter_context(patch.object(bundles.TrashMover, 'move', move_and_interrupt))
    if route == 'slot':
        stack.enter_context(patch.object(Path, 'home', return_value=root / 'home'))
        stack.enter_context(patch.object(slots, 'BASE', source.parent))
        stack.enter_context(patch.object(slots, 'stop'))
        stack.enter_context(patch.object(slots, 'stopped'))
        stack.enter_context(patch.object(cleanup, 'running_paths', return_value=[]))
        stack.enter_context(patch.object(slots, 'run', return_value=subprocess.CompletedProcess(
            [], 1, '', 'Domain (org.checklist.app.test1) not found.')))
        slots.destroy(slots.paths(1))
    else:
        repo = root / 'repo'
        if route == 'build':
            stack.enter_context(clean.build_lock(repo / '.local/build', True))
        cleaner = clean.Cleaner(repo, root / 'Applications/Checklist.app',
                                apply=True, process_reader=lambda: [],
                                status_reader=lambda keys: dict.fromkeys(keys, 'done'))
        (cleaner.builds if route == 'build' else cleaner.evidence)()
raise AssertionError(f'{route} did not reach its {point} interruption')
'''


class TrashCoverageBoundaryTests(unittest.TestCase):
    setUp = scratch_tests.CleanScratchTests.setUp
    write = scratch_tests.CleanScratchTests.write

    def retire_previous(self, bundle):
        argv = ['retire_old_bundles.py', '--retire-previous', str(bundle),
                '--applications-root', str(bundle.parent)]
        with patch.object(sys, 'argv', argv), redirect_stdout(io.StringIO()) as output:
            self.assertEqual(bundles.main(), 0, output.getvalue())
        self.assertFalse(bundle.exists())
        destination, = self.trash.glob(bundle.stem + '-*.app')
        return destination

    @staticmethod
    def allocation(path):
        result = subprocess.check_output(['/usr/bin/du', '-sk', str(path)])
        return int(result.split(b'\t', 1)[0]) * 1024

    def run_interrupted_cleanup(self, route, point):
        root = self.root / route
        trash = root / 'Trash'
        trash.mkdir(parents=True)
        repo = root / 'repo'
        build = repo / '.local/build'
        build.mkdir(parents=True)
        if route == 'build':
            installed = root / 'Applications/Checklist.app'
            info = {'source_fingerprint': 'b' * 64}
            self.write(installed, 'Contents/Resources/build-info.json', json.dumps(info).encode())
            (build / 'last-install.json').write_text(json.dumps({
                'installed': str(installed), 'previous_bundle': None, 'build': info}))
            source = build / ('swiftpm-' + 'a' * 20)
        elif route == 'evidence':
            source = repo / '.local/evidence/CL-1'
            self.write(source, 'files.json', b'[{"ticket": "CL-1"}]')
        else:
            source = root / 'slots/slot-1'
            self.write(source, 'slot.json', b'{"slot": 1}')
            (root / 'home/Library/Preferences').mkdir(parents=True)
            (root / 'home/Library/Saved Application State').mkdir()
        payload = b'original fixture payload' * 8192
        if point == 'hard link':
            source.write_bytes(payload)
        else:
            self.write(source, 'payload', payload)
        identity = bundles.trash_identity(source.lstat())
        args = json.dumps([str(root), str(source), route, point])
        with patch.dict(os.environ, CHECKLIST_TRASH_DIR=str(trash)):
            child = subprocess.run([sys.executable, '-B', '-c', _INTERRUPTED_CLEANUP_CHILD],
                                   cwd=Path(__file__).resolve().parents[1], input=args,
                                   text=True, capture_output=True, timeout=30)
            self.assertEqual(child.returncode, 77, (child.stdout, child.stderr))
            observed = json.loads(child.stdout.splitlines()[-1])['destination']
            ledger = bundles.trash_move_ledger_path()
            self.assertEqual(ledger.parent, root)
            rows = [json.loads(line) for line in ledger.read_text().splitlines() if line]
            intent, = [row for row in rows if row['state'] == 'intent']
            outcomes = [row for row in rows if row['id'] == intent['id'] and row['state'] != 'intent']
            self.assertEqual((intent['route'], intent['source']), (route, str(source)))
            self.assertEqual(intent['identity'], identity)
            if point == 'after record':
                self.assertEqual(len(outcomes), 1, rows)
                outcome, = outcomes
                self.assertEqual((outcome['state'], outcome['destination']), ('moved', observed))
            else:
                self.assertEqual(outcomes, [])

            cleanup = scratch_tests.cleanup
            if point in ('after Trash', 'after record', 'unreadable'):
                destination = Path(observed)
                self.assertEqual(list(trash.iterdir()), [destination])
                self.assertFalse(source.exists())
                self.assertEqual(bundles.trash_identity(destination.lstat()), identity)
                self.assertEqual((destination / 'payload').read_bytes(), payload)
                original = self.allocation(destination)
                self.write(destination, 'extra', b'written after interruption' * 4096)
                expected = self.allocation(destination)
                self.assertGreater(expected, original)
                if point == 'unreadable':
                    with patch.object(cleanup, 'du_sizes', side_effect=PermissionError('fixture prevents sizing')):
                        report = cleanup.trash_usage([build])
                    self.assertIsNone(report['trash_bytes'], report)
                    self.assertEqual(report['trash_verified_bytes'], 0, report)
                    self.assertEqual(report['trash_coverage']['status'], 'incomplete', report)
                    self.assertTrue(any(str(destination) in reason and 'fixture prevents sizing' in reason
                                        for reason in report['trash_coverage']['reasons']), report)
                else:
                    report = cleanup.trash_usage([build])
                    self.assertEqual((report['trash_bytes'], report['trash_verified_bytes']),
                                     (expected, expected), report)
                    self.assertEqual(report['trash_coverage']['status'], 'complete', report)
            else:
                report = cleanup.trash_usage([build])
                self.assertEqual((report['trash_bytes'], report['trash_verified_bytes']), (0, 0), report)
                if point == 'replacement':
                    destination = Path(observed)
                    self.assertEqual(list(trash.iterdir()), [destination])
                    self.assertFalse(source.exists())
                    self.assertNotEqual(bundles.trash_identity(destination.lstat()), identity)
                    self.assertGreater(self.allocation(destination), 0)
                    parked = root / 'parked'
                    self.assertEqual(bundles.trash_identity(parked.lstat()), identity)
                    self.assertEqual((parked / 'payload').read_bytes(), payload)
                    self.assertEqual(report['trash_coverage']['status'], 'incomplete', report)
                    self.assertTrue(any(str(destination) in reason for reason in
                                        report['trash_coverage']['reasons']), report)
                elif point == 'hard link':
                    destination = Path(observed)
                    self.assertEqual(list(trash.iterdir()), [destination])
                    self.assertGreater(self.allocation(destination), 0)
                    for path in (source, destination):
                        self.assertEqual(bundles.trash_identity(path.lstat()), identity)
                        self.assertEqual(path.lstat().st_nlink, 2)
                        self.assertEqual(path.read_bytes(), payload)
                else:
                    self.assertEqual(list(trash.iterdir()), [])
                    remaining = source if point == 'before stage' else Path(intent['staged'])
                    self.assertEqual(bundles.trash_identity(remaining.lstat()), identity)
                    self.assertEqual((remaining / 'payload').read_bytes(), payload)
                    if point == 'before Trash':
                        self.assertFalse(source.exists())
            self.assertIn('destination', intent)
            destination = Path(intent['destination'])
            self.assertEqual(destination.parent, trash)
            self.assertEqual(intent['destination_parent'], bundles.trash_parent_identity(trash.lstat()))
            if observed is not None:
                self.assertEqual(destination, Path(observed))

    def assert_interrupted_cleanup_routes(self, point):
        for route in ('build', 'evidence', 'slot'):
            with self.subTest(route=route):
                self.run_interrupted_cleanup(route, point)

    def test_route_interruption_before_staging_preserves_source_at_original_path(self):
        self.assert_interrupted_cleanup_routes('before stage')

    def test_interrupted_build_file_with_hard_link_in_trash_preserves_both_paths(self):
        self.run_interrupted_cleanup('build', 'hard link')

    def test_route_interruption_before_native_trash_preserves_staged_source(self):
        self.assert_interrupted_cleanup_routes('before Trash')

    def test_route_interruption_after_native_trash_recovers_current_allocation(self):
        self.assert_interrupted_cleanup_routes('after Trash')

    def test_route_interruption_after_record_has_a_durable_outcome(self):
        self.assert_interrupted_cleanup_routes('after record')

    def test_route_interruption_with_replaced_destination_excludes_its_allocation(self):
        self.assert_interrupted_cleanup_routes('replacement')

    def test_interrupted_route_with_unreadable_destination_keeps_coverage_incomplete(self):
        self.run_interrupted_cleanup('build', 'unreadable')

    def test_replacement_during_sizing_reports_the_orphan_in_the_same_report(self):
        cleanup = scratch_tests.cleanup
        bundle = self.root / 'Applications/.Checklist-previous-20260101T000000Z-1.app'
        contents = b'confirmed move' * 2000
        self.write(bundle, 'payload', contents)
        du_sizes = cleanup.du_sizes
        replaced = []
        with patch.dict(os.environ, CHECKLIST_TRASH_DIR=str(self.trash)):
            destination = self.retire_previous(bundle)
            ledger = bundles.trash_move_ledger_path()

            def lose_ledger(paths, **options):
                if not replaced:
                    ledger.rename(self.root / 'old-ledger')
                    replaced.append(True)
                return du_sizes(paths, **options)

            with patch.object(cleanup, 'du_sizes', side_effect=lose_ledger):
                report = cleanup.trash_usage()
        self.assertEqual(replaced, [True])
        self.assertEqual(report['trash_verified_bytes'], self.allocation(destination), report)
        receipt, = report['unledgered_moves']
        self.assertEqual((receipt['source'], receipt['trash'], receipt['bytes']),
                         (str(bundle), str(destination), len(contents)))
        self.assertEqual(report['trash_coverage']['status'], 'incomplete')
        self.assertIn('ledger replaced during run', report['trash_coverage']['reasons'])

    def test_pre_upgrade_move_is_excluded_from_the_recorded_route_scope(self):
        cleanup = scratch_tests.cleanup
        applications = self.root / 'Applications'
        old = applications / '.Checklist-previous-20260101T000000Z-1.app'
        legacy_payload = b'legacy allocation' * 18_000
        self.write(old, 'payload', legacy_payload)
        with patch.dict(os.environ, CHECKLIST_TRASH_DIR=str(self.trash)):
            # The previous standalone route called the rename without recording a receipt.
            unrecorded = bundles.trash(old)
            self.assertEqual((unrecorded / 'payload').read_bytes(), legacy_payload)
            self.assertGreater(self.allocation(unrecorded), 0)
            self.assertFalse(bundles.trash_move_ledger_path().exists())

            report = cleanup.trash_usage()
            self.assertEqual(report['trash_verified_bytes'], 0)
            self.assertEqual(report['trash_coverage']['status'], 'incomplete')
            self.assertIsNone(report['trash_coverage']['ledger_started_at'])
            self.assertFalse(bundles.trash_move_ledger_path().exists())

            current = applications / '.Checklist-previous-20260102T000000Z-2.app'
            self.write(current, 'payload', b'new allocation' * 5_000)
            lower = datetime.now(timezone.utc)
            recorded = self.retire_previous(current)
            upper = datetime.now(timezone.utc)
            report = cleanup.trash_usage()
            measured = self.allocation(recorded)
            self.assertGreater(measured, 0)
            self.assertEqual(report['trash_bytes'], measured)
            self.assertEqual(report['trash_verified_bytes'], measured)
            coverage = report['trash_coverage']
            self.assertEqual(coverage['status'], 'complete', report)
            self.assertEqual(coverage['pre_ledger_moves'],
                             'unreceipted moves before ledger start are unknown and excluded')
            self.assertEqual(coverage['recorded_routes'], ['build', 'bundle', 'evidence', 'scratch', 'slot'])
            self.assertTrue(lower <= datetime.fromisoformat(coverage['ledger_started_at']) <= upper, coverage)
            self.assertEqual((unrecorded / 'payload').read_bytes(), legacy_payload)

    def test_undated_receipts_stay_readable_before_and_after_the_first_dated_intent(self):
        cleanup = scratch_tests.cleanup
        applications = self.root / 'Applications'
        old = applications / '.Checklist-previous-20260101T000000Z-1.app'
        self.write(old, 'payload', b'old recorded allocation' * 5_000)
        with patch.dict(os.environ, CHECKLIST_TRASH_DIR=str(self.trash)):
            recorded_before_upgrade = self.retire_previous(old)
            ledger = bundles.trash_move_ledger_path()
            rows = [json.loads(line) for line in ledger.read_text().splitlines() if line]
            for row in rows:
                row.pop('recorded_at', None)
            ledger.write_text(''.join(json.dumps(row) + '\n' for row in rows))

            old_allocation = self.allocation(recorded_before_upgrade)
            report = cleanup.trash_usage()
            self.assertEqual(report['trash_verified_bytes'], old_allocation)
            self.assertEqual(report['trash_coverage']['status'], 'incomplete')
            self.assertIsNone(report['trash_coverage']['ledger_started_at'])

            current = applications / '.Checklist-previous-20260102T000000Z-2.app'
            self.write(current, 'payload', b'current recorded allocation' * 3_000)
            recorded = self.retire_previous(current)
            report = cleanup.trash_usage()
            self.assertEqual(report['trash_coverage']['status'], 'complete', report)
            started = report['trash_coverage']['ledger_started_at']
            self.assertIsNotNone(started)
            self.assertEqual(report['trash_verified_bytes'], old_allocation + self.allocation(recorded))

            recorded.rename(self.root / 'restored-after-upgrade.app')
            report = cleanup.trash_usage()
            self.assertEqual(report['trash_verified_bytes'], old_allocation)
            self.assertEqual(report['trash_coverage']['ledger_started_at'], started)

    def test_generated_shared_ledger_stage_outcome_matrix(self):
        cleanup = scratch_tests.cleanup
        for route in sorted(bundles.TRASH_MOVE_ROUTES):
            for outcome in ('interrupted', 'restored', 'replacement retained'):
                with self.subTest(route=route, outcome=outcome):
                    fixture = self.root / route / outcome
                    source = fixture / 'candidate'
                    self.write(source, 'payload', b'authorized entry')
                    trash = fixture / 'trash'
                    trash.mkdir()
                    with patch.dict(os.environ, CHECKLIST_TRASH_DIR=str(trash)):
                        with bundles.TrashReceiptBatch(route, [source]) as ledger:
                            if outcome == 'replacement retained':
                                source.rename(fixture / 'parked')
                                self.write(source, 'payload', b'replacement entry')
                                ledger.retain(source)
                            else:
                                staged = ledger.stage(source)
                                if outcome == 'restored':
                                    self.assertTrue(ledger.restore(source))
                                    ledger.retain(source)
                        report = cleanup.trash_usage()
                    self.assertEqual(report['trash_verified_bytes'], 0)
                    coverage = report['trash_coverage']
                    if outcome == 'interrupted':
                        self.assertEqual(coverage['status'], 'incomplete', report)
                        self.assertEqual(coverage['current_usage'], 'unknown', report)
                        self.assertEqual((staged / 'payload').read_bytes(), b'authorized entry')
                        self.assertTrue(any(str(staged) in reason for reason in coverage['reasons']), coverage)
                    else:
                        self.assertEqual(coverage['status'], 'complete', report)
                        self.assertTrue((source / 'payload').is_file())
                        self.assertEqual(list(trash.iterdir()), [])


class ScratchTrashSizeTests(unittest.TestCase):
    setUp = scratch_tests.CleanScratchTests.setUp
    item = scratch_tests.CleanScratchTests.item
    write = scratch_tests.CleanScratchTests.write
    mark = scratch_tests.CleanScratchTests.mark
    run_cleanup = scratch_tests.CleanScratchTests.run_cleanup

    def test_scratch_retains_recorded_stage_after_relocation(self):
        for journal, relocation in itertools.product(('standalone', 'scratch'), ('nested', 'candidate root')):
            with self.subTest(journal=journal, relocation=relocation), \
                 patch.dict(os.environ, CHECKLIST_TRASH_DIR=str(self.trash)):
                if relocation == 'candidate root':
                    source = self.root / f'source-{journal}'
                    root = self.item(f'workspace-{journal}-root')
                    root.rename(self.root / f'parked-{journal}')
                else:
                    root = self.item(f'workspace-{journal}-nested')
                    source = root / 'original-parent' / 'previous'
                self.write(source, 'work', b'unique data')
                staged = record_recovery_stage(source, journal)
                recorded = staged.stat()
                if relocation == 'candidate root':
                    moved = staged.rename(root)
                else:
                    new_parent = staged.parent.rename(staged.parent.with_name('new-parent'))
                    moved = (new_parent / staged.name).rename(new_parent / 'recovered-work')
                self.assertTrue(os.path.samestat(moved.stat(), recorded))
                self.mark(root, release=True)
                _, rows = self.run_cleanup(apply=True)
                moves = [row for row in rows if row['action'] == 'trash_move']
                if moves:
                    move, = moves
                    removed = Path(move['trash']) / moved.relative_to(root)
                    self.assertTrue(os.path.samestat(removed.stat(), recorded))
                    self.assertEqual((removed / 'work').read_bytes(), b'unique data')
                self.assertEqual(moves, [], rows)
                self.assertTrue(os.path.samestat(moved.stat(), recorded))
                self.assertEqual((moved / 'work').read_bytes(), b'unique data')
                self.assertIn('recovery', str(rows))
                # Move the held workspace beyond the next subtest's enumeration.
                root.rename(self.root / f'held-{journal}-{relocation}')

    def test_session_size_refuses_if_the_caller_scratch_root_cannot_be_observed(self):
        cleanup = scratch_tests.cleanup
        root = self.item('large-workspace')
        self.write(root, 'bytes', os.urandom(8192))
        scratch = root.parent
        original = cleanup.path_stamp

        def deny(path, **kwargs):
            if Path(path) == scratch:
                raise PermissionError('fixture cannot stat the caller scratch root')
            return original(path, **kwargs)

        with patch.object(cleanup, 'path_stamp', side_effect=deny):
            with self.assertRaisesRegex(PermissionError, 'cannot stat the caller'):
                cleanup.session_storage(self.sessions, 'session')

    def test_reports_recorded_trash_allocations_and_excludes_removed_or_unrelated_items(self):
        cleanup = scratch_tests.cleanup
        self.enterContext(patch.dict(os.environ, CHECKLIST_TRASH_DIR=str(self.trash)))
        root = self.item('released')
        self.write(root, 'real-bytes', os.urandom(28_000))
        self.write(self.trash, 'unrelated', os.urandom(64_000))
        self.mark(root, release=True)
        expected = cleanup.du_sizes([root])[root]
        self.assertEqual(cleanup.trash_usage()['trash_bytes'], 0)

        code, rows = self.run_cleanup(apply=True)
        self.assertEqual(code, 0)
        move, = (row for row in rows if row['action'] == 'trash_move')
        self.assertFalse(root.exists())
        output = io.StringIO()
        groups = cleanup.storage_groups(self.sessions, self.qualification, self.repo)
        with redirect_stdout(output):
            report = cleanup.storage_report(groups, 50e9)
        self.assertEqual(json.loads(output.getvalue())['trash_bytes'], expected)
        self.assertEqual(report['trash_unverified_bytes'], 0)
        Path(move['trash']).rename(self.root / 'restored-by-owner')
        self.assertEqual(cleanup.trash_usage()['trash_bytes'], 0)


class CleanupSizeTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix='checklist-size-test-')
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)

    def write(self, name):
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(b'allocated data' * 4096)
        return path

    @staticmethod
    def du(paths):
        result = subprocess.run(['/usr/bin/du', '-sk', *map(str, paths)],
                                capture_output=True, text=True, check=True)
        return {Path(name): int(size) * 1024 for size, name in
                (line.split('\t', 1) for line in result.stdout.splitlines())}

    def test_many_held_folders_and_qualification_share_one_scan(self):
        qualification = self.root / 'qualification'
        held = []
        for index in range(48):
            held.append(self.write(f'qualification/held-{index}/managed/item').parents[1])
        calls = []
        lock = threading.Lock()

        def read(paths):
            with lock:
                calls.extend(paths)
            return self.du(paths)

        sizer = background_sizes({'qualification': [qualification]}, held,
                                 size_reader=read, workers=3, chunk=5)
        with ThreadPoolExecutor(max_workers=8) as pool:
            rows = list(pool.map(lambda path: sizer([path])[path], held))
        self.assertEqual(sizer([qualification]), self.du([qualification]))
        self.assertEqual(rows, [self.du([path])[path] for path in held])
        self.assertEqual(set(calls), set(held))
        self.assertEqual(len(calls), len(held))
        # Repeated report/row reads use the completed results.
        self.assertEqual(sizer(held), dict(zip(held, rows)))
        self.assertEqual(len(calls), len(held))

    def test_nested_targets_partition_container_without_ancestor_rescan(self):
        self.write('scratch/pass/package/src/file')
        self.write('scratch/pass/other/file')
        self.write('scratch/remainder/file')
        scratch = self.root / 'scratch'
        container = scratch / 'pass'
        package = container / 'package'
        source = package / 'src'
        calls = []

        def read(paths):
            calls.extend(paths)
            return self.du(paths)

        requested = [scratch, container, package, source]
        sizer = background_sizes({'scratch': [scratch], 'overlap': [container]},
                                 [package, source], size_reader=read, chunk=2)
        self.assertEqual(sizer(requested), {path: self.du([path])[path] for path in requested})
        self.assertEqual(len(calls), len(set(calls)))
        self.assertTrue(all(not any(a in b.parents for b in calls) for a in calls))
        self.assertNotIn(scratch, calls)
        self.assertNotIn(container, calls)
        self.assertNotIn(package, calls)
        self.assertIn(source, calls)

    def test_target_split_sizes_a_held_target_with_parallel_jobs(self):
        # CL-376: one large held workspace is not one serial du.
        for name in ['a/x/1', 'a/y/2', 'b/z/3', 'top']:
            self.write('scratch/held/' + name)
        for index in range(70):
            self.write(f'scratch/held/wide/{index}')
        self.write('scratch/other/file')
        scratch = self.root / 'scratch'
        held = scratch / 'held'
        (held / 'link').symlink_to(self.root, target_is_directory=True)
        calls = []
        lock = threading.Lock()

        def read(paths):
            with lock:
                calls.extend(paths)
            return self.du(paths)

        sizer = background_sizes({'scratch': [scratch]}, [held], size_reader=read, target_split=2)
        self.assertEqual(sizer([held, scratch]), {path: self.du([path])[path] for path in (held, scratch)})
        self.assertEqual(len(calls), len(set(calls)))
        self.assertTrue(all(not any(a in b.parents for b in calls) for a in calls))
        self.assertNotIn(held, calls)
        self.assertLessEqual({held / 'a/x', held / 'a/y', held / 'b/z', held / 'top', held / 'link'}, set(calls))
        # A folder wider than the bound stays one job; a link is never traversed.
        self.assertIn(held / 'wide', calls)
        self.assertFalse(any(held / 'wide' in path.parents or held / 'link' in path.parents for path in calls))
        # The default keeps a target as one job.
        calls.clear()
        sizer = background_sizes({'scratch': [scratch]}, [held], size_reader=read)
        self.assertEqual(sizer([held]), self.du([held]))
        self.assertIn(held, calls)

    def test_symlink_target_is_not_traversed(self):
        self.write('outside/private/file')
        self.write('scratch/retained/file')
        scratch = self.root / 'scratch'
        link = scratch / 'link'
        link.symlink_to(self.root / 'outside', target_is_directory=True)
        calls = []

        def read(paths):
            calls.extend(paths)
            return {path: 1 for path in paths}

        sizer = background_sizes({'scratch': [scratch]}, [link / 'private'], size_reader=read)
        sizer([scratch])
        self.assertIn(link, calls)
        self.assertEqual(sizer([link / 'private']), {})
        self.assertFalse(any(link in path.parents for path in calls))

    def test_large_directory_jobs_are_independent_and_group_roots_split_twice(self):
        for package in ('a', 'b', 'c'):
            self.write(f'scratch/w10/{package}/tree/item')
        self.write('scratch/readme')
        scratch = self.root / 'scratch'
        round_root = scratch / 'w10'
        calls = []
        lock = threading.Lock()

        def read(paths):
            with lock:
                calls.append(list(paths))
            return self.du(paths)

        sizer = background_sizes({'scratch': [scratch], 'nested': [round_root]},
                                 size_reader=read, workers=2, chunk=16)
        self.assertEqual(sizer([scratch, round_root]),
                         {path: self.du([path])[path] for path in (scratch, round_root)})
        directories = [path for batch in calls for path in batch if path.is_dir()]
        self.assertEqual(set(directories), set(round_root.iterdir()))
        self.assertTrue(all(len(batch) == 1 for batch in calls if any(path.is_dir() for path in batch)))
        flattened = [path for batch in calls for path in batch]
        self.assertEqual(len(flattened), len(set(flattened)))
        self.assertTrue(all(not any(a in b.parents for b in flattened) for a in flattened))

    def test_worker_bound_and_missing_root(self):
        for index in range(20):
            self.write(f'root/{index}/file')
        active = maximum = 0
        lock = threading.Lock()

        def read(paths):
            nonlocal active, maximum
            with lock:
                active += 1
                maximum = max(active, maximum)
            time.sleep(.005)
            with lock:
                active -= 1
            return {path: 1 for path in paths}

        root = self.root / 'root'
        missing = self.root / 'missing'
        sizer = background_sizes({'scratch': [root, missing]}, list(root.iterdir()),
                                 size_reader=read, workers=2, chunk=1)
        self.assertEqual(sizer([root])[root], root.lstat().st_blocks * 512 + 20)
        self.assertEqual(sizer([missing]), {})
        self.assertLessEqual(maximum, 2)
        self.assertGreater(maximum, 0)


class NativeTrashReceiptTests(unittest.TestCase):
    setUp = build_tests.CleanupTests.setUp
    info = build_tests.CleanupTests.info
    record = build_tests.CleanupTests.record
    handin = build_tests.CleanupTests.handin
    move = build_tests.CleanupTests.move
    move_batch = build_tests.CleanupTests.move_batch

    def run_fixture_native_move(self, args, destination, invoke, options):
        self.assertTrue(options['capture_output'])
        native_source = Path(args[-1])
        if args[0] == '/usr/bin/trash':
            # The original reviewer fixture moved the source and returned text.
            native_source.rename(destination)
            return subprocess.CompletedProcess(
                args, 0, f'# Moved "{native_source}" to "{destination}"\n', '')
        self.assertEqual(args[:4], ['/usr/bin/osascript', '-l', 'JavaScript', '-e'])
        operation = 'trashItemAtURLResultingItemURLError(source, destination, error)'
        self.assertEqual(args[4].count(operation), 1)
        script = args[4].replace(
            operation, 'moveItemAtURLToURLError(source, fixtureDestination, error)').replace(
            'destination[0].path', 'fixtureDestination.path')
        self.assertNotIn('trashItemAtURLResultingItemURLError', script)
        fixture_url = f'\nconst fixtureDestination = $.NSURL.fileURLWithPath({json.dumps(str(destination))});'
        script = script.replace("ObjC.import('Foundation');", "ObjC.import('Foundation');" + fixture_url)
        return invoke([*args[:4], script, *args[5:]], **options)

    def assert_native_evidence_receipt(self, name):
        clean = build_tests.clean
        cleanup = build_tests.clean_scratch
        source = self.handin(name)
        contents = b'receipt must follow this evidence' * 4096
        (source / 'payload').write_bytes(contents)
        identity = bundles.trash_identity(source.lstat())
        with patch.dict(os.environ, CHECKLIST_TRASH_DIR=str(self.trash)), \
             patch.object(cleanup.publication, 'publication_path',
                          return_value=self.root / 'publication.lock'), \
             redirect_stdout(io.StringIO()) as output:
            cleaner = clean.Cleaner(self.repo, self.installed, apply=True,
                                    process_reader=lambda: [],
                                    status_reader=lambda keys: {'CL-1': 'done'})
            cleaner.evidence()
            usage = cleanup.trash_usage([self.build])
        rows = list(map(json.loads, output.getvalue().splitlines()))
        receipt, = (row for row in rows if row['action'] == 'trashed')
        destination = Path(receipt['trash'])
        self.assertEqual(destination.parent, self.trash)
        self.assertTrue(destination.name.startswith(name), receipt)
        self.assertFalse(source.exists())
        self.assertEqual((destination / 'payload').read_bytes(), contents)
        self.assertEqual(bundles.trash_identity(destination.lstat()), identity)
        size_output = subprocess.check_output(['/usr/bin/du', '-sk', str(destination)])
        allocated = int(size_output.split(b'\t', 1)[0]) * 1024
        self.assertGreater(allocated, 0)
        self.assertEqual(usage['trash_bytes'], allocated, {'rows': rows, 'usage': usage})
        self.assertFalse(cleaner.failed, rows)
        self.assertGreaterEqual(receipt['final_gate_ms'], receipt['residual_window_ms'])

    def test_native_result_for_newline_evidence_preserves_move_receipt(self):
        self.assert_native_evidence_receipt('CL-1\nevidence')

    def test_native_result_for_crlf_evidence_preserves_allocated_bytes(self):
        self.assert_native_evidence_receipt('CL-1\r\nevidence')

    def test_single_native_transport_preserves_legal_path_delimiters(self):
        invoke = subprocess.run
        for name in ('new\nline', 'carriage\rreturn', 'tab\t"quoted"\\backslash', 'trailing-space '):
            with self.subTest(name=name):
                source = self.root / name
                source.mkdir()
                destination = self.trash / name
                identity = bundles.trash_identity(source.lstat())
                with patch.object(bundles.subprocess, 'run', side_effect=lambda args, **options:
                                  self.run_fixture_native_move(args, destination, invoke, options)):
                    result = bundles.native_trash(source)
                self.assertEqual(result, destination)
                self.assertFalse(source.exists())
                self.assertEqual(bundles.trash_identity(result.lstat()), identity)

    def test_native_batch_retains_replaced_stage_and_confirms_unchanged_sibling(self):
        source = self.root / '.protected.checklist-trash-stage'
        control = self.root / '.unchanged.checklist-trash-stage'
        source.mkdir()
        control.mkdir()
        expected = {path: bundles.trash_identity(path.lstat())[:2] for path in (source, control)}
        parked = self.root / 'original'
        destination = self.trash / 'control'
        invoke = subprocess.run

        def replace_at_launch(args, **options):
            source.rename(parked)
            source.mkdir()
            (source / '.checklist-workspace.json').write_text('held replacement')
            return self.run_fixture_native_move(args, destination, invoke, options)

        with patch.dict(os.environ), patch.object(bundles.subprocess, 'run', side_effect=replace_at_launch):
            os.environ.pop('CHECKLIST_TRASH_DIR', None)
            outcomes = bundles.trash_many([source, control], identities=expected)
        self.assertIsInstance(outcomes[source], ValueError)
        self.assertIn('identity changed', str(outcomes[source]))
        self.assertEqual((source / '.checklist-workspace.json').read_text(), 'held replacement')
        self.assertEqual(bundles.trash_identity(parked.lstat())[:2], expected[source])
        self.assertEqual(outcomes[control], destination)
        self.assertEqual(bundles.trash_identity(destination.lstat())[:2], expected[control])
        self.assertEqual(list(self.trash.iterdir()), [destination])

    def test_temporary_trash_retains_replaced_stage(self):
        source = self.root / '.protected.checklist-trash-stage'
        source.mkdir()
        expected = bundles.trash_identity(source.lstat())[:2]
        source.rename(self.root / 'original')
        source.mkdir()
        (source / '.checklist-workspace.json').write_text('held replacement')
        with patch.dict(os.environ, CHECKLIST_TRASH_DIR=str(self.trash)):
            outcomes = bundles.trash_many([source], identities={source: expected})
        self.assertIsInstance(outcomes[source], ValueError)
        self.assertIn('identity changed', str(outcomes[source]))
        self.assertEqual((source / '.checklist-workspace.json').read_text(), 'held replacement')
        self.assertEqual(list(self.trash.iterdir()), [])


class SharedTrashGateTests(unittest.TestCase):
    def test_gate_retains_stage_whose_journal_appears_during_route_protection(self):
        cleanup = build_tests.clean_scratch
        for journal in ('standalone', 'scratch'):
            with self.subTest(journal=journal), tempfile.TemporaryDirectory(dir='/private/tmp') as directory:
                root = Path(directory)
                candidate, trash = root / 'candidate', root / 'Trash'
                source = candidate / 'old-parent' / 'previous'
                source.mkdir(parents=True)
                (source / 'work').write_bytes(b'only copy')
                with patch.dict(os.environ, CHECKLIST_TRASH_DIR=str(trash)), \
                     patch.object(bundles.publication, 'publication_path', return_value=root / 'publication.lock'):
                    staged = record_recovery_stage(source, journal)
                    identity = staged.stat()
                    parent = staged.parent.rename(candidate / 'new-parent')
                    protected = (parent / staged.name).rename(parent / 'recovered-work')
                    ledger = (bundles.trash_move_ledger_path() if journal == 'standalone'
                              else cleanup.stage_records_path())
                    parked = ledger.rename(root / 'hold-until-gate')
                    planned = cleanup.inventory(candidate)
                    mover = bundles.TrashMover()
                    destination = mover.prepare(candidate, planned[candidate])

                    def check_protections():
                        self.assertFalse(ledger.exists())
                        parked.rename(ledger)
                        return cleanup.inventory(candidate)

                    def check_entries():
                        actual = cleanup.inventory(candidate, require_stable_directories=True)
                        self.assertEqual(actual, planned)
                        return actual

                    observed = []

                    def sample():
                        observed.append(True)
                        return []

                    with self.assertRaisesRegex(bundles.TrashHold, 'recovery'):
                        bundles.final_trash_move(
                            check_protections=check_protections, check_entries=check_entries,
                            process_reader=sample, roots=(candidate,), move=lambda: mover.move(candidate, destination))
                    self.assertEqual(observed, [])
                    self.assertEqual(list(trash.iterdir()), [])
                    self.assertTrue(os.path.samestat(protected.stat(), identity))
                    self.assertEqual((protected / 'work').read_bytes(), b'only copy')

    def test_callbacks_observe_in_order_and_rename_once(self):
        cleanup = build_tests.clean_scratch
        with tempfile.TemporaryDirectory(dir='/private/tmp') as directory:
            root = Path(directory)
            source, trash = root / 'source', root / 'Trash'
            source.mkdir()
            (source / 'payload').write_text('verified')
            planned = cleanup.inventory(source)
            order = []

            def check_entries():
                order.append('entries')
                actual = cleanup.inventory(source, require_stable_directories=True)
                self.assertEqual(actual, planned)
                return actual

            def sample():
                order.append('process')
                return cleanup.ProcessSnapshot(())

            with patch.dict(os.environ, CHECKLIST_TRASH_DIR=str(trash)):
                mover = bundles.TrashMover()
                destination = mover.prepare(source, planned[source])

                def rename():
                    order.append('rename')
                    return mover.move(source, destination)

                result, timings = bundles.final_trash_move(
                    check_tickets=lambda: order.append('tickets'),
                    check_protections=lambda: order.append('protections'),
                    check_entries=check_entries, process_reader=sample, roots=(source,), move=rename)
            self.assertEqual(order, ['tickets', 'protections', 'entries', 'process', 'rename'])
            self.assertEqual(result, destination)
            self.assertFalse(source.exists())
            self.assertEqual((destination / 'payload').read_text(), 'verified')
            self.assertGreaterEqual(timings['final_gate_ms'], timings['residual_window_ms'])
            self.assertGreaterEqual(timings['residual_window_ms'], 0)

    def test_every_failed_observation_prevents_dispatch(self):
        phases = ('tickets', 'protections', 'entries', 'process')
        for index, refused in enumerate(phases):
            with self.subTest(refused=refused):
                order = []
                source = Path('/fixture/source')
                identity = (42, 101)

                def observe(phase, value=None):
                    order.append(phase)
                    if phase == refused and phase != 'process':
                        raise ValueError('refused ' + phase)
                    return value

                def sample():
                    handles = [identity] if refused == 'process' else []
                    return observe('process', bundles.ProcessSnapshot((), handles))

                with self.assertRaises(bundles.TrashGateError):
                    bundles.final_trash_move(
                        check_tickets=lambda: observe('tickets'),
                        check_protections=lambda: observe('protections'),
                        check_entries=lambda: observe('entries', {source: identity}),
                        process_reader=sample, roots=(source,), move=lambda: order.append('rename'))
                self.assertEqual(order, list(phases[:index + 1]))


if __name__ == '__main__':
    unittest.main()
