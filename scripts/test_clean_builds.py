#!/usr/bin/env python3
"""Cleanup safety tests: only temporary trees; never native Trash/live slots."""
import contextlib
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time
import stat
import unittest
from unittest.mock import MagicMock, patch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'script'))
import clean_builds as clean
import clean_scratch
import test_instances as slots


class CleanupTests(unittest.TestCase):
    def setUp(self):
        # Caller scratch markers must not protect disposable cleanup fixtures.
        self.temp = tempfile.TemporaryDirectory(dir='/private/tmp')
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name).resolve()
        self.repo = self.root / 'repo'; self.repo.mkdir()
        self.build = self.repo / '.local/build'; self.build.mkdir(parents=True)
        self.evidence = self.repo / '.local/evidence'; self.evidence.mkdir()
        self.apps = self.root / 'Applications'; self.apps.mkdir()
        self.installed = self.apps / 'Checklist.app'
        self.previous = self.apps / '.Checklist-previous-20261022T010203Z-10.app'
        self.live = self.root / 'live'; self.live.mkdir()
        self.base = self.root / 'slots'; self.base.mkdir()
        self.trash = self.root / 'Trash'; self.trash.mkdir()
        publication = patch.object(clean_scratch.publication, 'publication_path',
                                   return_value=self.root / 'publication.lock')
        publication.start()
        self.addCleanup(publication.stop)
        self.cli_roots = ['--sessions-root', str(self.root / 'sessions'),
                          '--qualification-root', str(self.root / 'qualification')]
        self.ids = ['a'*64, 'b'*64, 'c'*64]
        self.info(self.installed, self.ids[0]); self.info(self.previous, self.ids[1])
        self.record()
        self.moves = []
        self.processes = []
        self.statuses = {'CL-1': 'done', 'CL-2': 'active'}
        for name, value in [('BASE', self.base), ('LIVE', self.live)]:
            p = patch.object(slots, name, value); p.start(); self.addCleanup(p.stop)
        p = patch.object(slots, 'live_root', return_value=self.live); p.start(); self.addCleanup(p.stop)
        # post_install never reaches the real scratch, sessions or CLI (CL-359 release step).
        self.releases = []
        p = patch.object(clean, 'release_done', side_effect=lambda repo: self.releases.append(repo) or 0)
        p.start(); self.addCleanup(p.stop)
        self.cleaner = clean.Cleaner(self.repo, self.installed, process_reader=lambda: self.processes,
                                     mover=self.move, batch_mover=self.move_batch, status_reader=lambda keys: dict(self.statuses))

    def info(self, bundle, key):
        p = bundle / 'Contents/Resources/build-info.json'; p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(json.dumps({'source_fingerprint': key}))

    def record(self, previous=True):
        (self.build / 'last-install.json').write_text(json.dumps({'installed': str(self.installed),
            'previous_bundle': str(self.previous) if previous else None,
            'build': {'source_fingerprint': self.ids[0]}}))

    def capture(self, key):
        p = self.build / key; p.mkdir()
        (p / 'capture-manifest.json').write_text(json.dumps({'source_fingerprint': key}))
        for name in ['build-info.json', 'build-verification.json', 'last-install.json', 'build-timings.jsonl']:
            (p / name).write_text('receipt')
        for name in ['source', 'Checklist.app', '.build', 'products']:
            (p / name).mkdir(); (p / name / 'bytes').write_bytes(b'output')
        (p / 'unknown-note').write_text('preserve')
        return p

    def handin(self, name='CL-1'):
        p = self.evidence / name; p.mkdir(parents=True)
        (p / 'files.json').write_text(json.dumps([{'ticket': 'CL-1'}]))
        (p / 'report').write_text('evidence')
        return p

    def slot(self):
        p = slots.paths(1); p['folder'].mkdir()
        (p['folder'] / 'slot.json').write_text(json.dumps({'slot': 1}))
        return p

    def move(self, p):
        destination = self.trash / str(len(self.moves))
        p.rename(destination); self.moves.append((p, destination)); return destination

    def move_batch(self, paths):
        return {p: self.move(p) for p in paths}

    def run_clean(self, method, apply=False):
        self.cleaner.apply = apply
        output = io.StringIO()
        with contextlib.redirect_stdout(output): method()
        return [json.loads(line) for line in output.getvalue().splitlines() if line.startswith('{')]

    def test_coverage_and_index_selection_evidence_survives_preview_and_apply(self):
        paths = [self.build / 'test-impact-map.json', self.build / 'test-impact-index.json',
                 self.build / 'index-inputs.json']
        for path in paths: path.write_text('selection evidence')
        for apply in (False, True):
            reports = self.run_clean(self.cleaner.builds, apply)
            selected = [report for report in reports if report['kind'] == 'test_selection_cache']
            self.assertEqual(len(selected), 3)
            self.assertTrue(all(report['action'] == 'kept' for report in selected))
            self.assertTrue(all(path.exists() for path in paths))
        self.assertEqual(self.moves, [])

    def test_preview_changes_nothing_and_apply_preserves_both_builds_and_all_receipts(self):
        captures = [self.capture(key) for key in self.ids]
        before = {p: p.read_bytes() for p in self.repo.rglob('*') if p.is_file()}
        self.run_clean(self.cleaner.builds)
        self.assertEqual(before, {p:p.read_bytes() for p in self.repo.rglob('*') if p.is_file()})
        self.run_clean(self.cleaner.builds, True)
        self.assertEqual(len(self.moves), 4)
        for p in captures[:2]: self.assertTrue((p/'source/bytes').exists())
        for name in ['capture-manifest.json', 'build-info.json', 'build-verification.json', 'last-install.json', 'build-timings.jsonl', 'unknown-note']:
            self.assertTrue((captures[2]/name).exists())
        self.assertEqual(self.cleaner.moved, 4 * len(b'output'))
        self.assertEqual(sum(clean.size_of(clean.inventory(p)) for _,p in self.moves), self.cleaner.moved)

    def test_only_unpaired_legacy_scratch_is_retired_current_configurations_stay_warm(self):
        legacy = self.build / ('swiftpm-'+'1'*20); legacy.mkdir(); (legacy/'object').write_text('old')
        for token in ['2'*20, '3'*20]:
            (self.build/('swiftpm-'+token)).mkdir(); (self.build/('lane-'+token)/'source').mkdir(parents=True)
        self.run_clean(self.cleaner.builds, True)
        self.assertFalse(legacy.exists()); self.assertEqual(len(self.moves), 1)
        self.assertEqual(len(list(self.build.glob('swiftpm-*'))), 2)

    def test_checkout_install_preview_uses_bundle_identities_and_reports_sizes(self):
        captures = [self.capture(key) for key in self.ids]
        reports = self.run_clean(self.cleaner.builds)
        self.assertEqual([r['path'] for r in reports if r['action'] == 'kept'],
                         [str(p) for p in captures[:2]])
        eligible = [r for r in reports if r['action'] == 'eligible']
        self.assertEqual(len(eligible), 4)
        self.assertTrue(all(r['bytes'] == len(b'output') for r in eligible))
        self.assertEqual(self.moves, [])

    def test_other_checkout_install_ignores_stale_missing_or_invalid_local_receipt(self):
        captures = [self.capture(key) for key in self.ids]
        receipt = self.build / 'last-install.json'
        for state in ['stale', 'absent', 'invalid']:
            with self.subTest(state=state):
                if state == 'stale':
                    receipt.write_text(json.dumps({'installed': str(self.installed),
                        'build': {'source_fingerprint': 'd'*64}, 'previous_bundle': '/old/absent.app'}))
                elif state == 'absent': receipt.unlink()
                else: receipt.write_text('{')
                reports = self.run_clean(self.cleaner.builds)
                self.assertEqual(sum(r['action'] == 'eligible' for r in reports), 4)
                self.assertTrue(all(str(p) in [r['path'] for r in reports if r['action'] == 'kept']
                                    for p in captures[:2]))
        self.assertEqual(self.moves, [])
        self.run_clean(self.cleaner.builds, True)
        self.assertEqual(len(self.moves), 4)
        self.assertTrue(all((p/'source/bytes').exists() for p in captures[:2]))

    def test_missing_previous_identity_retains_every_build(self):
        self.capture(self.ids[2]); shutil.rmtree(self.previous)
        with self.assertRaises(OSError):
            self.run_clean(self.cleaner.builds, True)
        self.assertEqual(self.moves, [])

    def test_other_checkout_reinstall_same_fingerprint_ignores_missing_older_predecessor(self):
        captures = [self.capture(key) for key in self.ids]
        newer = self.apps/'.Checklist-previous-20261023T010203Z-20.app'
        self.info(newer, self.ids[0])
        shutil.rmtree(self.previous)
        reports = self.run_clean(self.cleaner.builds)
        self.assertEqual(clean.installation(self.build, self.installed),
                         ({self.ids[0]}, [self.installed, newer]))
        self.assertEqual([r['path'] for r in reports if r['action'] == 'kept'],
                         [str(captures[0])])
        eligible = [r for r in reports if r['action'] == 'eligible']
        self.assertEqual(len(eligible), 8)
        self.assertTrue(all(r['bytes'] == len(b'output') for r in eligible))
        self.assertEqual(self.moves, [])

    def test_unreadable_installed_or_previous_identity_retains_every_build_and_reports_reason(self):
        captures = [self.capture(key) for key in self.ids]
        before = {p: p.read_bytes() for folder in captures for p in folder.rglob('*') if p.is_file()}
        for bundle in [self.installed, self.previous]:
            for state in ['missing', 'invalid']:
                with self.subTest(bundle=bundle, state=state):
                    path = bundle/'Contents/Resources/build-info.json'
                    if state == 'missing': path.unlink()
                    else: path.write_text(json.dumps({'source_fingerprint': 'invalid'}))
                    output = io.StringIO()
                    with patch.object(sys, 'argv', ['clean_builds.py', '--preview', '--only', 'builds',
                            '--repo', str(self.repo), '--installed-app', str(self.installed), *self.cli_roots]), \
                         patch.dict(os.environ, CHECKLIST_TRASH_DIR=str(self.trash)), \
                         patch.object(clean_scratch.publication, 'publication_path',
                                      return_value=self.root / 'publication.lock'), \
                         contextlib.redirect_stdout(output):
                        self.assertEqual(clean.main(), 1)
                    reports = [json.loads(line) for line in output.getvalue().splitlines()]
                    self.assertEqual(reports[0]['action'], 'kept_error')
                    self.assertTrue(reports[0]['reason'])
                    self.assertFalse(any(r['action'] == 'eligible' for r in reports))
                    self.assertEqual(before, {p: p.read_bytes() for folder in captures for p in folder.rglob('*') if p.is_file()})
                    self.info(bundle, self.ids[0] if bundle == self.installed else self.ids[1])
        self.assertEqual(self.moves, [])

    def test_newest_previous_bundle_wins_over_stale_record_and_older_bundles(self):
        for key in self.ids: self.capture(key)
        newer = self.apps/'.Checklist-previous-20261023T010203Z-20.app'
        self.info(newer, self.ids[2])
        reports = self.run_clean(self.cleaner.builds)
        self.assertTrue(any(r['path'] == str(self.build/self.ids[1]/'source')
                            and r['action'] == 'eligible' for r in reports))
        self.assertTrue(any(r['path'] == str(self.build/self.ids[2])
                            and r['action'] == 'kept' for r in reports))
        (newer/'Contents/Resources/build-info.json').unlink()
        with self.assertRaises(OSError): self.run_clean(self.cleaner.builds, True)
        self.assertEqual(self.moves, [])

    def test_ambiguous_previous_bundles_retain_every_build(self):
        self.capture(self.ids[2])
        self.info(self.apps/'.Checklist-previous-20261022T010203Z-11.app', self.ids[2])
        with self.assertRaisesRegex(ValueError, 'ambiguous'):
            self.run_clean(self.cleaner.builds, True)
        self.assertEqual(self.moves, [])

    def test_missing_recorded_previous_cannot_fall_back_to_older_survivor(self):
        self.capture(self.ids[2])
        self.info(self.apps/'.Checklist-previous-20261021T010203Z-9.app', self.ids[2])
        shutil.rmtree(self.previous)
        with self.assertRaises(OSError): self.run_clean(self.cleaner.builds, True)
        self.assertEqual(self.moves, [])

    def test_unreadable_identity_shape_retains_every_build(self):
        self.capture(self.ids[2])
        (self.installed/'Contents/Resources/build-info.json').write_text('[]')
        with self.assertRaisesRegex(ValueError, 'source fingerprint'):
            self.run_clean(self.cleaner.builds, True)
        self.assertEqual(self.moves, [])

    def test_first_install_without_previous_can_retire_old_outputs(self):
        self.record(False); shutil.rmtree(self.previous); self.capture(self.ids[2])
        self.run_clean(self.cleaner.builds, True); self.assertEqual(len(self.moves),4)

    def test_no_previous_and_stale_receipt_cannot_prove_first_install(self):
        self.record(False); shutil.rmtree(self.previous); self.info(self.installed, 'd'*64)
        self.capture(self.ids[2])
        with self.assertRaisesRegex(ValueError, 'previous bundle identity'):
            self.run_clean(self.cleaner.builds, True)
        self.assertEqual(self.moves, [])

    def test_build_process_preserves_entire_capture(self):
        p = self.capture(self.ids[2]); self.processes = [p/'source/Package.swift']
        reports = self.run_clean(self.cleaner.builds, True)
        self.assertTrue(all((p/name/'bytes').exists() for name in ['source', 'Checklist.app', '.build', 'products']))
        self.assertEqual(len(reports), 1); self.assertIn('uses this capture', reports[0]['reason'])
        self.assertEqual(self.moves, [])

    def test_running_copied_bundle_preserves_its_checkout_capture(self):
        p = self.capture(self.ids[2])
        bundle = self.apps/'Renamed Qualification.app'; self.info(bundle, self.ids[2])
        self.processes = [bundle/'Contents/MacOS/ChecklistApp']
        reports = self.run_clean(self.cleaner.builds, True)
        self.assertEqual(reports[0]['action'], 'kept')
        self.assertIn('running app bundle', reports[0]['reason'])
        self.assertTrue((p/'source').exists()); self.assertEqual(self.moves, [])

    def test_running_test_slot_bundle_outside_applications_preserves_capture(self):
        p = self.capture(self.ids[2])
        bundle = self.base/'slot-1/Checklist Test 1.app'; self.info(bundle, self.ids[2])
        self.processes = [bundle/'Contents/MacOS/ChecklistService']
        reports = self.run_clean(self.cleaner.builds, True)
        self.assertEqual(reports[0]['action'], 'kept')
        self.assertTrue((p/'source').exists()); self.assertEqual(self.moves, [])

    def test_copied_bundle_starts_before_batch_preserves_its_capture(self):
        p = self.capture(self.ids[2])
        bundle = self.apps/'Renamed Qualification.app'; self.info(bundle, self.ids[2])
        with patch.object(self.cleaner, 'process_reader', side_effect=[[], [bundle/'Contents/MacOS/ChecklistApp']]):
            reports = self.run_clean(self.cleaner.builds, True)
        self.assertTrue(all(r['action'] == 'kept' for r in reports))
        self.assertTrue((p/'source').exists()); self.assertEqual(self.moves, [])

    # CL-447: a destroyed slot bundle in the Trash that lost build-info.json, or is gone.
    def stale_main(self, mode, processes):
        """Run main() for the build pass with the Trash and the process paths of the fixture."""
        cleaner = clean.Cleaner
        def make(*args, **kwargs):
            return cleaner(*args, process_reader=lambda: processes, mover=self.move,
                           batch_mover=self.move_batch, **kwargs)
        output = io.StringIO()
        with patch.object(clean, 'trash_root', return_value=self.trash), patch.object(clean, 'Cleaner', make), \
             patch.object(sys, 'argv', ['clean_builds.py', mode, '--only', 'builds', '--repo', str(self.repo),
                                        '--installed-app', str(self.installed), *self.cli_roots]), \
             patch.object(clean, 'storage_report'), patch.object(clean, 'background_sizes', return_value=None), \
             contextlib.redirect_stdout(output):
            status = clean.main()
        return status, [json.loads(line) for line in output.getvalue().splitlines()]

    def test_trash_slot_bundle_without_build_info_or_gone_is_stale_and_exits_zero(self):
        cases = [(state, mode) for state in ['no build-info', 'bundle gone'] for mode in ['--preview', '--apply']]
        for index, (state, mode) in enumerate(cases):
            with self.subTest(state=state, mode=mode):
                capture = self.capture(str(index + 1) * 64)
                folder = self.trash / ('slot-1-Checklist-' + str(index) * 32)
                bundle = folder / 'Checklist Test 1.app'
                if state == 'no build-info': (bundle / 'Contents/MacOS').mkdir(parents=True)
                else: folder.mkdir()
                status, reports = self.stale_main(mode, [bundle / 'Contents/MacOS/ChecklistService'])
                self.assertEqual(status, 0)
                stale = [r for r in reports if r['action'] == 'stale_trash_reference']
                self.assertEqual([(r['path'], r['kind'], r['bytes']) for r in stale],
                                 [(str(bundle), 'running_bundle', None)])
                self.assertIn('no build-info.json' if state == 'no build-info' else 'is gone', stale[0]['reason'])
                self.assertFalse(any(r['action'] == 'kept_error' for r in reports))
                # The pass still decides the other items.
                wanted = 'trashed' if mode == '--apply' else 'eligible'
                outputs = [r for r in reports if r.get('kind') == 'build_output' and Path(r['path']).parent == capture]
                self.assertEqual(len(outputs), 4)
                self.assertEqual({r['action'] for r in outputs}, {wanted})
                self.assertEqual((capture / 'source').exists(), mode == '--preview')
                self.assertTrue((capture / 'capture-manifest.json').exists())

    def test_other_bundle_read_errors_still_exit_non_zero(self):
        capture = self.capture(self.ids[2])
        def bundle(index, trashed):
            parent = self.trash / ('slot-2-Checklist-' + str(index) * 32) if trashed else self.base / f'slot-{index}'
            return parent / 'Checklist Test 2.app'
        cases = [('trash invalid json', True, '{'),
                 ('trash invalid fingerprint', True, json.dumps({'source_fingerprint': 'invalid'})),
                 ('trash build-info is a folder', True, 'folder'),
                 ('outside trash no build-info', False, 'missing'),
                 ('outside trash bundle gone', False, 'absent')]
        index = 0
        for name, trashed, content in cases:
            for mode in ['--preview', '--apply']:
                index += 1
                with self.subTest(case=name, mode=mode):
                    path = bundle(index, trashed)
                    info = path / 'Contents/Resources/build-info.json'
                    if content != 'absent': (path / 'Contents/MacOS').mkdir(parents=True)
                    if content == 'folder': info.mkdir(parents=True)
                    elif content not in ('missing', 'absent'):
                        info.parent.mkdir(parents=True); info.write_text(content)
                    status, reports = self.stale_main(mode, [path / 'Contents/MacOS/ChecklistService'])
                    self.assertEqual(status, 1)
                    self.assertEqual([r['action'] for r in reports if r['action'] != 'summary'], ['kept_error'])
                    self.assertTrue((capture / 'source').exists()); self.assertEqual(self.moves, [])

    def test_stale_trash_reference_appearing_before_the_batch_is_reported_once(self):
        capture = self.capture(self.ids[2])
        bundle = self.trash / ('slot-1-Checklist-' + 'd4' * 16) / 'Checklist Test 1.app'
        (bundle / 'Contents').mkdir(parents=True)
        path = bundle / 'Contents/MacOS/ChecklistApp'
        with patch.object(clean, 'trash_root', return_value=self.trash), \
             patch.object(self.cleaner, 'process_reader', side_effect=[[path], [path]]):
            reports = self.run_clean(self.cleaner.builds, True)
        self.assertEqual([r['path'] for r in reports if r['action'] == 'stale_trash_reference'], [str(bundle)])
        self.assertFalse(self.cleaner.failed)
        self.assertFalse((capture / 'source').exists())

    def test_unreadable_running_bundle_identity_retains_every_build(self):
        self.capture(self.ids[2])
        bundle = self.apps/'Renamed Qualification.app'; bundle.mkdir()
        self.processes = [bundle/'Contents/MacOS/ChecklistApp']
        with self.assertRaises(OSError): self.run_clean(self.cleaner.builds, True)
        self.assertEqual(self.moves, [])

    def test_live_store_overlap_is_never_retired(self):
        p = self.capture(self.ids[2]); self.live = p/'source'
        with patch.object(slots,'live_root', return_value=self.live): self.run_clean(self.cleaner.builds,True)
        self.assertTrue((p/'source/bytes').exists())

    def test_explicit_keep_protects_build_evidence_and_idle_slot(self):
        p = self.capture(self.ids[2]); e=self.handin(); slot=self.slot()
        self.cleaner.keep = [p,e,slot['folder']]
        self.run_clean(self.cleaner.builds,True); self.run_clean(self.cleaner.evidence,True)
        with patch.object(slots,'launch_state',return_value={'registered':False}), patch.object(slots,'processes',return_value={}):
            with patch.object(slots,'destroy') as destroy: self.run_clean(self.cleaner.test_slots,True)
            destroy.assert_not_called()
        self.assertEqual(self.moves,[])

    def marker(self, root, released=False):
        clean_scratch.write_marker(root, 'fixture-session', 'persistent test workspace')
        if released: clean_scratch.write_marker(root, 'fixture-session', release=True)

    def assert_marker_keeps(self, method, path, reason='persistent workspace marker'):
        for apply in [False, True]:
            reports = self.run_clean(method, apply)
            report = next(r for r in reports if r['path'] == str(path))
            self.assertEqual(report['action'], 'kept', report)
            self.assertIn(reason, report['reason'])
            self.assertTrue(path.exists())
        self.assertEqual(self.moves, [])

    def test_evidence_workspace_markers_at_root_child_and_ancestor(self):
        for location in ['root', 'child', 'ancestor']:
            with self.subTest(location=location):
                p = self.handin('round-' + location + '/CL-1')
                root = p if location == 'root' else p / 'nested' if location == 'child' else p.parent
                root.mkdir(exist_ok=True)
                self.marker(root)
                self.assert_marker_keeps(self.cleaner.evidence, p)

    def test_invalid_linked_and_unreadable_workspace_markers_keep_evidence(self):
        for kind in ['malformed', 'linked', 'unreadable']:
            with self.subTest(kind=kind):
                p = self.handin(kind + '/CL-1')
                marker = p / clean_scratch.WORKSPACE_MARKER
                if kind == 'malformed': marker.write_text('{')
                elif kind == 'linked': marker.symlink_to(p / 'report')
                else: self.marker(p)
                native_open = clean_scratch.os.open
                def read(path, *args, **kwargs):
                    if kind == 'unreadable' and Path(path) == marker:
                        raise PermissionError('fixture unreadable marker')
                    return native_open(path, *args, **kwargs)
                with patch.object(clean_scratch.os, 'open', side_effect=read):
                    self.assert_marker_keeps(self.cleaner.evidence, p, 'invalid/unreadable workspace marker')

    def test_released_workspace_marker_does_not_bypass_open_ticket_or_inner_marker(self):
        p = self.handin('released/CL-1-CL-2'); self.marker(p, released=True)
        reports = self.run_clean(self.cleaner.evidence, True)
        self.assertTrue(p.exists()); self.assertIn('open or unknown', reports[-1]['reason'])
        self.statuses['CL-2'] = 'done'
        nested = p / 'nested'; nested.mkdir(); self.marker(nested)
        self.assert_marker_keeps(self.cleaner.evidence, p)
        clean_scratch.write_marker(nested, 'fixture-session', release=True)
        reports = self.run_clean(self.cleaner.evidence)
        self.assertEqual(reports[-1]['action'], 'eligible')
        self.run_clean(self.cleaner.evidence, True)
        self.assertFalse(p.exists()); self.assertEqual(len(self.moves), 1)

    def test_marked_capture_protects_every_output_and_unpaired_scratch(self):
        p = self.capture(self.ids[2]); self.marker(p)
        scratch = self.build / ('swiftpm-' + '1'*20); scratch.mkdir(); self.marker(scratch)
        for apply in [False, True]:
            reports = self.run_clean(self.cleaner.builds, apply)
            self.assertEqual(len(reports), 5)
            self.assertTrue(all(r['action'] == 'kept' and 'workspace marker' in r['reason'] for r in reports))
        self.assertEqual(self.moves, [])
        self.assertTrue((p/'source/bytes').exists()); self.assertTrue(scratch.exists())

    def test_marked_idle_slot_never_destroys(self):
        p = self.slot(); self.marker(p['folder'])
        with patch.object(slots, 'launch_state', return_value={'registered': False}), \
             patch.object(slots, 'processes', return_value={}), patch.object(slots, 'destroy') as destroy:
            self.assert_marker_keeps(self.cleaner.test_slots, p['folder'])
            destroy.assert_not_called()

    def test_ancestor_marker_added_before_evidence_move_is_rechecked(self):
        p = self.handin(); calls = 0
        def processes():
            nonlocal calls
            calls += 1
            if calls == 2: self.marker(self.evidence)
            return []
        self.cleaner.process_reader = processes
        reports = self.run_clean(self.cleaner.evidence, True)
        self.assertEqual(reports[-1]['action'], 'kept')
        self.assertIn('workspace marker', reports[-1]['reason'])
        self.assertTrue(p.exists()); self.assertEqual(self.moves, [])

    def test_ancestor_marker_added_before_build_batch_is_rechecked(self):
        p = self.capture(self.ids[2]); calls = 0
        def processes():
            nonlocal calls
            calls += 1
            if calls == 2: self.marker(p)
            return []
        self.cleaner.process_reader = processes
        reports = self.run_clean(self.cleaner.builds, True)
        self.assertTrue(all(r['action'] == 'kept' and 'workspace marker' in r['reason'] for r in reports))
        self.assertEqual(self.moves, [])

    def test_post_install_honors_workspace_markers(self):
        current = self.capture(self.ids[0])
        obsolete = self.capture(self.ids[2]); self.marker(obsolete)
        scratch = self.build / ('swiftpm-' + '1'*20); scratch.mkdir(); self.marker(scratch)
        self.cleaner.apply = True
        with patch.object(clean, 'Cleaner', return_value=self.cleaner), contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(clean.post_install(self.repo, current), 0)
        self.assertEqual(self.moves, [])
        self.assertTrue((obsolete/'source/bytes').exists()); self.assertTrue(scratch.exists())

    def test_swiftpm_cyclic_and_dangling_links_retained_in_preview_and_apply(self):
        for kind in ['cycle', 'dangling']:
            with self.subTest(kind=kind):
                scratch = self.build / ('swiftpm-' + ('1' if kind == 'cycle' else '2')*20)
                scratch.mkdir(); link = scratch / 'link'
                link.symlink_to('link' if kind == 'cycle' else 'missing')
                for apply in [False, True]:
                    reports = self.run_clean(self.cleaner.builds, apply)
                    report = next(r for r in reports if r['path'] == str(scratch))
                    self.assertEqual(report['action'], 'kept', report)
                    self.assertIn('unresolved SwiftPM link', report['reason'])
                    self.assertIn(str(link), report['reason'])
                    self.assertTrue(scratch.exists())
        self.assertEqual(self.moves, [])

    def test_open_and_unknown_evidence_retained_done_or_canceled_trashed(self):
        p=self.handin('CL-1-CL-2'); self.run_clean(self.cleaner.evidence,True); self.assertTrue(p.exists())
        self.statuses.pop('CL-2'); self.run_clean(self.cleaner.evidence,True); self.assertTrue(p.exists())
        self.statuses['CL-2']='canceled'; self.run_clean(self.cleaner.evidence,True); self.assertFalse(p.exists())
        self.assertTrue(self.moves[0][1].exists())

    def test_owner_record_decides_before_files_json_and_folder_name(self):
        # files.json and the name say CL-2 (open); owner.json registers CL-1 (Done).
        p=self.handin('CL-2-handin'); (p/'files.json').write_text(json.dumps([{'ticket':'CL-2'}]))
        clean_scratch.write_owner_record(p,['CL-1'],'evidence','fixture')
        rows=self.run_clean(self.cleaner.evidence,True)
        row=next(r for r in rows if r.get('path')==str(p))
        self.assertEqual((row['action'],row['registration'],row['tickets']),('trashed','owner.json',['CL-1']))
        # An open registered ticket keeps its folder even when the name says Done.
        q=self.handin('CL-1-open'); clean_scratch.write_owner_record(q,['CL-2'],'evidence')
        self.run_clean(self.cleaner.evidence,True); self.assertTrue(q.exists())

    def test_invalid_owner_record_retains_and_unregistered_folders_are_listed(self):
        bad=self.handin('CL-1-bad'); (bad/'owner.json').write_text('{"version": 1, "kind": "evidence", "tickets": []}')
        old=self.handin('CL-1-old')
        loose=self.evidence/'store-copy'; loose.mkdir(); (loose/'checklist.sqlite').write_bytes(b'db')
        rows=self.run_clean(self.cleaner.evidence,True); self.cleaner.apply=False
        self.assertTrue(bad.exists())
        self.assertEqual(next(r for r in rows if r.get('path')==str(old))['registration'],'unregistered')
        output=io.StringIO()
        with contextlib.redirect_stdout(output): clean.finish(self.cleaner)
        summary=json.loads(output.getvalue())
        self.assertIn(str(old),summary['unregistered']); self.assertIn(str(loose),summary['unregistered'])
        self.assertNotIn(str(bad),summary['unregistered'])

    def test_registered_store_copy_in_evidence_retires_whole_on_done(self):
        p=self.evidence/'qualification-copy'; (p/'managed').mkdir(parents=True); (p/'checklist.sqlite').write_bytes(b'db')
        clean_scratch.write_owner_record(p,['CL-1'],'evidence')
        self.run_clean(self.cleaner.evidence,True); self.assertFalse(p.exists())

    def test_build_capture_and_slot_reports_carry_registration(self):
        old=self.capture('d'*64); clean_scratch.write_owner_record(old,['CL-7'],'build')
        bare=self.capture('e'*64)
        rows=self.run_clean(self.cleaner.builds)
        child=next(r for r in rows if r.get('path')==str(old/'source'))
        self.assertEqual((child['capture_registration'],child['tickets']),('owner.json',['CL-7']))
        self.assertIn(str(bare),self.cleaner.unregistered); self.assertNotIn(str(old),self.cleaner.unregistered)
        p=self.slot(); (p['folder']/'slot.json').write_text(json.dumps({'slot':1,'tickets':['CL-3']}))
        self.assertEqual(clean.slot_registration(p),{'registration':'slot.json','tickets':['CL-3']})
        (p['folder']/'slot.json').write_text(json.dumps({'slot':1}))
        self.assertEqual(clean.slot_registration(p)['registration'],'unregistered')

    def test_post_install_runs_release_done_after_build_cleanup(self):
        current=self.capture(self.ids[0]); self.cleaner.apply=True
        with patch.object(clean,'Cleaner',return_value=self.cleaner), contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(clean.post_install(self.repo,current),0)
            self.assertEqual(self.releases,[self.repo])
            self.assertFalse((self.build/'.build-lock').exists())
            # A failed release reports failure but never undoes the build cleanup.
            self.assertEqual(clean.post_install(self.repo,current,release=lambda repo:1),1)

    def test_manifest_mixed_tickets_override_folder_done_key(self):
        p=self.handin(); (p/'files.json').write_text(json.dumps([{'ticket':'CL-2'}]))
        self.run_clean(self.cleaner.evidence,True); self.assertTrue(p.exists())

    def test_nested_round_selects_ticket_children_preserves_unscoped_round_logs(self):
        p=self.handin('integration-23/CL-1'); log=p.parent/'round.log'; log.write_text('retain')
        self.run_clean(self.cleaner.evidence,True)
        self.assertFalse(p.exists()); self.assertTrue(log.exists())

    def test_explicit_cleanup_manifest_scopes_round_folder(self):
        p=self.evidence/'round';p.mkdir();(p/'cleanup.json').write_text(json.dumps({'tickets':['CL-1','CL-2']}))
        self.run_clean(self.cleaner.evidence,True);self.assertTrue(p.exists())
        self.statuses['CL-2']='done';self.run_clean(self.cleaner.evidence,True);self.assertFalse(p.exists())

    def test_malformed_manifest_and_unscoped_evidence_are_retained(self):
        # CL-359 rework: an unreadable record or no owner retains the folder without failing the run.
        p=self.handin();(p/'files.json').write_text('[{')
        unknown=self.evidence/'unknown';unknown.mkdir();(unknown/'report').write_text('retain')
        reports=self.run_clean(self.cleaner.evidence,True)
        self.assertTrue(p.exists());self.assertTrue(unknown.exists());self.assertFalse(self.cleaner.failed)
        self.assertIn('ownership record unreadable', next(r for r in reports if r['path']==str(p))['reason'])
        # An entry with no ticket key falls back to the folder name (CL-1 is done).
        (p/'files.json').write_text('[{}]'); self.run_clean(self.cleaner.evidence,True)
        self.assertFalse(p.exists());self.assertTrue(unknown.exists());self.assertFalse(self.cleaner.failed)

    def test_symlinked_roots_items_and_nested_links_never_escape(self):
        outside=self.root/'outside';outside.mkdir();(outside/'CL-1').mkdir()
        (self.evidence/'alias').symlink_to(outside, target_is_directory=True)
        p=self.handin();(p/'link').symlink_to(self.live, target_is_directory=True)
        self.run_clean(self.cleaner.evidence,True)
        self.assertEqual(self.moves,[]);self.assertTrue((outside/'CL-1').exists())
        with self.assertRaises(ValueError): clean.Cleaner(self.evidence/'alias', self.installed)

    def test_installed_and_previous_app_overlap_never_moves(self):
        for app in [self.installed, self.previous]:
            self.cleaner.item(app,'fixture')
        self.assertEqual(self.moves,[])

    def test_process_inspection_failure_does_not_move_anything(self):
        self.handin()
        with patch.object(self.cleaner,'process_reader',side_effect=ValueError('unknown process state')):
            self.run_clean(self.cleaner.evidence,True)
        self.assertEqual(self.moves,[]);self.assertTrue(self.cleaner.failed)

    def test_process_start_between_plan_and_move_retains_evidence(self):
        p=self.handin()
        with patch.object(self.cleaner,'process_reader',side_effect=[[],[p/'report']]):
            self.run_clean(self.cleaner.evidence,True)
        self.assertEqual(self.moves,[])

    def test_evidence_batch_uses_two_snapshots_and_rechecks_only_selected_paths(self):
        handins = sorted(self.handin('round/package-' + str(n)) for n in range(12))
        kept = self.evidence / 'unscoped'; kept.mkdir()
        (kept / 'log').write_text('keep')
        with patch.object(self.cleaner, 'process_reader', return_value=[]) as reader, \
             patch.object(clean, 'inventory', wraps=clean.inventory) as inventories, \
             patch.object(self.cleaner, 'batch_mover', wraps=self.move_batch) as mover:
            reports = self.run_clean(self.cleaner.evidence, True)
        self.assertEqual(reader.call_count, 2)
        mover.assert_called_once_with(handins)
        self.assertEqual([call.args[0] for call in inventories.call_args_list],
                         [handins[0].parent, kept] + handins)
        self.assertEqual(sum(r['action'] == 'trashed' for r in reports), 12)
        self.assertTrue(kept.exists())

    def test_evidence_batch_new_use_keeps_only_the_used_handin(self):
        used = self.handin('round/used'); idle = self.handin('round/idle')
        with patch.object(self.cleaner, 'process_reader', side_effect=[[], [used / 'report']]) as reader:
            reports = self.run_clean(self.cleaner.evidence, True)
        self.assertEqual(reader.call_count, 2)
        self.assertTrue(used.exists()); self.assertFalse(idle.exists())
        self.assertIn('uses this path', next(r for r in reports if r['path'] == str(used))['reason'])

    def test_deep_store_copy_is_sized_once_and_reported_as_one_retained_container(self):
        store = self.evidence / 'round/copy'
        deep = store / 'managed/source-captures' / '/'.join('level-' + str(n) for n in range(40))
        deep.mkdir(parents=True)
        (store / 'checklist.sqlite').write_bytes(b'store')
        # Internal file names and manifests are not cleanup hand-ins.
        (deep / 'files.json').write_text('[{"ticket":"CL-1"}]')
        (deep / 'CL-1').mkdir(); (deep / 'CL-1/log').write_bytes(b'retain')
        handin = self.handin('round/handin')
        expected = clean.size_of(clean.inventory(store))
        with patch.object(clean, 'inventory', wraps=clean.inventory) as inventories:
            reports = self.run_clean(self.cleaner.evidence, True)
        self.assertEqual([c.args[0] for c in inventories.call_args_list], [store.parent, handin])
        retained = [r for r in reports if r['action'] == 'kept']
        self.assertEqual({r['path'] for r in retained}, {str(store.parent), str(store)})
        report = next(r for r in retained if r['path'] == str(store))
        self.assertEqual(report['bytes'], expected)
        self.assertIn('store/source tree retained', report['reason'])
        self.assertTrue((deep / 'CL-1/log').exists())

    def test_kept_evidence_needs_no_process_observation(self):
        self.handin('CL-2')
        with patch.object(self.cleaner, 'process_reader', side_effect=AssertionError('retained item scanned')):
            self.run_clean(self.cleaner.evidence, True)
        self.assertEqual(self.moves, [])

    def test_ticket_reopened_between_plan_and_move_retains_evidence(self):
        self.handin()
        with patch.object(self.cleaner,'status_reader',side_effect=[{'CL-1':'done'},{'CL-1':'active'}]):
            self.run_clean(self.cleaner.evidence,True)
        self.assertEqual(self.moves,[])

    def test_changed_tree_between_inspection_and_move_is_retained(self):
        p=self.handin(); calls=0
        def process_reader():
            nonlocal calls
            calls+=1
            if calls==1:(p/'new').write_text('new work')
            return []
        self.cleaner.process_reader=process_reader
        self.run_clean(self.cleaner.evidence,True)
        self.assertEqual(self.moves,[]);self.assertTrue(self.cleaner.failed)

    def test_install_changes_before_batch_retains_remaining_outputs(self):
        self.capture(self.ids[2])
        calls=0
        def processes():
            nonlocal calls
            calls+=1
            if calls==2:self.info(self.installed, 'd'*64)
            return []
        with patch.object(self.cleaner, 'process_reader', side_effect=processes):
            self.run_clean(self.cleaner.builds, True)
        self.assertEqual(self.moves, [])

    def test_build_lock_refuses_manual_apply_and_preview(self):
        lock=self.build/'.build-lock';lock.mkdir()
        for apply in [False,True]:
            with self.assertRaisesRegex(ValueError,'build lock held'):
                with clean.build_lock(self.build,apply):self.fail('should not enter')
        self.assertTrue(lock.exists())

    def test_apply_build_lease_blocks_other_commands_and_releases(self):
        with clean.build_lock(self.build,True):
            self.assertTrue((self.build/'.build-lock').exists())
            with self.assertRaises(ValueError):
                with clean.build_lock(self.build,True):pass
        self.assertFalse((self.build/'.build-lock').exists())

    def test_running_slot_registered_job_and_check_lock_are_retained(self):
        p=self.slot()
        cases=[({'registered':True},{},[]),({'registered':False},{'app':[42]},[]),
               ({'registered':False},{},[p['folder']/'check.log'])]
        with patch.object(slots,'destroy') as destroy:
            for launch,procs,paths in cases:
                self.processes=paths
                with patch.object(slots,'launch_state',return_value=launch),patch.object(slots,'processes',return_value=procs):
                    self.run_clean(self.cleaner.test_slots,True)
            (self.base/'.slot-1.lock').mkdir();self.processes=[]
            with patch.object(slots,'launch_state',side_effect=AssertionError('must not inspect locked slot')):
                self.run_clean(self.cleaner.test_slots,True)
            destroy.assert_not_called()
        self.assertTrue(p['folder'].exists())

    def test_idle_slot_preview_then_apply_uses_slot_lock_and_nonstopping_destroy(self):
        p=self.slot()
        def destroy(value, *, unused_only, verify_idle_protection):
            self.assertTrue(unused_only);self.assertTrue((self.base/'.slot-1.lock').exists())
            verify_idle_protection()
            self.move(value['folder'])
        with patch.object(slots,'launch_state',return_value={'registered':False}),patch.object(slots,'processes',return_value={}):
            with patch.object(slots,'destroy',side_effect=destroy) as mock:
                self.run_clean(self.cleaner.test_slots);mock.assert_not_called()
                self.run_clean(self.cleaner.test_slots,True);mock.assert_called_once()
        self.assertFalse(p['folder'].exists());self.assertFalse((self.base/'.slot-1.lock').exists())

    def test_slot_starts_after_lock_before_destroy_is_retained(self):
        self.slot()
        with patch.object(slots,'launch_state',side_effect=[{'registered':False},{'registered':True}]),patch.object(slots,'processes',return_value={}):
            with patch.object(slots,'destroy') as destroy: self.run_clean(self.cleaner.test_slots,True)
            destroy.assert_not_called()
        self.assertTrue(self.cleaner.failed)

    def test_unused_destroy_never_stops_a_running_slot(self):
        p=self.slot()
        with patch.object(slots,'stop') as stop,patch.object(slots,'launch_state',return_value={'registered':True}):
            with self.assertRaisesRegex(ValueError,'must be stopped'):slots.destroy(p,unused_only=True)
            stop.assert_not_called()

    def test_unused_destroy_refuses_external_check_with_open_file(self):
        p=self.slot()
        with patch.object(slots,'stopped'),patch.object(clean_scratch,'running_paths',return_value=[p['folder']/'report']),patch.object(slots,'run') as run:
            with self.assertRaisesRegex(ValueError,'running app or check'):slots.destroy(p,unused_only=True)
            run.assert_not_called()

    def test_slot_live_root_alias_is_refused(self):
        self.slot()
        with patch.object(slots,'LIVE',self.base/'slot-1/data'):
            with self.assertRaisesRegex(ValueError,'live root'):self.run_clean(self.cleaner.test_slots,True)
        self.assertEqual(self.moves,[])

    def test_status_file_project_duplicates_and_reload(self):
        path=self.root/'statuses.json';payload={'project_id':'project','tasks':[{'key':'CL-1','status_category':'done'}]}
        path.write_text(json.dumps(payload))
        reader=clean.status_reader(self.repo,Path('/unused'),'project',path)
        self.assertEqual(reader({'CL-1'}),{'CL-1':'done'})
        payload['tasks'][0]['status_category']='active';path.write_text(json.dumps(payload))
        self.assertEqual(reader({'CL-1'}),{'CL-1':'active'})
        payload['tasks']*=2;path.write_text(json.dumps(payload))
        with self.assertRaisesRegex(ValueError,'duplicate'):reader({'CL-1'})
        with self.assertRaisesRegex(ValueError,'project_id'):clean.status_rows({'project_id':'other'},'project')

    def test_cli_reads_only_scoped_statuses_from_project_folder_with_pagination(self):
        responses=[{'projects':[{'id':'project'}]},
                   {'tasks':[{'key':'CL-1','status_category':'done'}],'has_more':True,'next_cursor':'next'},
                   {'tasks':[{'key':'CL-2','status_category':'active'}],'has_more':False}]
        def run(command, **kwargs):
            self.assertEqual(kwargs['cwd'],self.repo)
            self.assertIn(command[2],['project_resolve','task_list'])
            args=json.loads(command[3])
            if command[2]=='task_list':self.assertEqual(args['fields'],['status_category'])
            return subprocess.CompletedProcess(command,0,json.dumps({'data':responses.pop(0)}),'')
        with patch.object(clean.subprocess,'run',side_effect=run):
            reader=clean.status_reader(self.repo,Path('/CLI'),None)
            self.assertEqual(reader({'CL-1','CL-2'}),{'CL-1':'done','CL-2':'active'})
        self.assertEqual(responses,[])

    def test_post_install_hook_is_after_checks_and_only_changes_post_install_tail(self):
        source=(ROOT/'script/build_and_run.sh').read_text()
        hook=source.index('post_install_cleanup()')
        self.assertGreater(hook,source.index('script/install_recovery.py" "$ROOT_DIR" "$DEST"'))
        self.assertGreater(hook,source.index('echo "Installed $DEST"'))
        self.assertIn('post_install_cleanup\n',source[hook:])
        self.assertNotIn('rm -',source[hook:])

    def test_post_install_requires_own_build_lease(self):
        (self.build/'.build-lock').mkdir()
        output=io.StringIO()
        with patch.object(clean,'Cleaner',return_value=self.cleaner), contextlib.redirect_stdout(output):
            # A held lease refuses the build cleanup; the release still runs (CL-359).
            self.assertEqual(clean.post_install(self.repo,self.build/self.ids[0]),1)
        rows=[json.loads(line) for line in output.getvalue().splitlines() if line.startswith('{')]
        failed=[r for r in rows if r.get('action')=='build_cleanup']
        self.assertEqual(len(failed),1); self.assertIn('build lock held',failed[0]['reason'])
        self.assertEqual(self.releases,[self.repo])
        self.assertTrue((self.build/'.build-lock').is_dir())

    def test_fingerprint_folder_with_only_build_info_is_kept_and_reported(self):
        # Build 165 (2f7a90c3...) holds only build-info.json: kept, reported, and the pass goes on.
        bare=self.build/('d'*64); bare.mkdir(); (bare/'build-info.json').write_text(json.dumps({'source_fingerprint':'d'*64}))
        old=self.capture(self.ids[2])
        for apply in (False,True):
            rows=self.run_clean(self.cleaner.builds,apply)
            kept=[r for r in rows if r.get('path')==str(bare)]
            self.assertEqual(len(kept),1); self.assertEqual(kept[0]['action'],'kept')
            self.assertIn('no capture manifest',kept[0]['reason'])
        self.assertEqual((bare/'build-info.json').read_text(),json.dumps({'source_fingerprint':'d'*64}))
        self.assertEqual(sorted(p.name for p in bare.iterdir()),['build-info.json'])
        self.assertFalse((old/'source').exists()); self.assertTrue((old/'capture-manifest.json').exists())
        # A malformed manifest is kept and reported the same way.
        broken=self.build/('e'*64); broken.mkdir(); (broken/'capture-manifest.json').write_text('{')
        rows=self.run_clean(self.cleaner.builds,True)
        self.assertIn('unreadable capture manifest',[r for r in rows if r.get('path')==str(broken)][0]['reason'])
        self.assertTrue(broken.exists())

    def test_post_install_release_runs_when_build_cleanup_fails(self):
        current=self.capture(self.ids[0]); self.cleaner.apply=True
        def broken():
            raise FileNotFoundError(2,'No such file or directory','capture-manifest.json')
        for release_result,expected in ((0,1),(1,1)):
            self.releases.clear(); output=io.StringIO()
            calls=[]
            release=lambda repo:calls.append(repo) or release_result
            with patch.object(clean,'Cleaner',return_value=self.cleaner), patch.object(self.cleaner,'builds',side_effect=broken), \
                    contextlib.redirect_stdout(output):
                self.assertEqual(clean.post_install(self.repo,current,release=release),expected)
            self.assertEqual(calls,[self.repo])
            rows=[json.loads(line) for line in output.getvalue().splitlines() if line.startswith('{')]
            summary=[r for r in rows if r.get('action')=='post_install'][0]
            self.assertEqual(summary['build_cleanup']['status'],'failed')
            self.assertIn('No such file or directory',summary['build_cleanup']['reason'])
            self.assertEqual(summary['release_done']['status'],{0: 'ok', 2: 'skipped'}.get(release_result, 'failed'))
            self.assertFalse((self.build/'.build-lock').exists())
        # The default release hook (patched in setUp) also runs after a failure.
        with patch.object(clean,'Cleaner',return_value=self.cleaner), patch.object(self.cleaner,'builds',side_effect=broken), \
                contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(clean.post_install(self.repo,current),1)
        self.assertEqual(self.releases,[self.repo])
        # A raising release is reported and never hides the build result.
        def raising(repo): raise RuntimeError('status reader crashed')
        output=io.StringIO()
        with patch.object(clean,'Cleaner',return_value=self.cleaner), contextlib.redirect_stdout(output):
            self.assertEqual(clean.post_install(self.repo,current,release=raising),1)
        summary=[json.loads(l) for l in output.getvalue().splitlines() if l.startswith('{') and '"post_install"' in l][0]
        self.assertEqual((summary['build_cleanup']['status'],summary['release_done']['status']),('ok','failed'))

    def test_build_info_inside_older_stage_is_preserved_before_trash(self):
        p=self.capture(self.ids[2]);(p/'build-info.json').unlink()
        self.info(p/'Checklist.app',self.ids[2])
        data=(p/'Checklist.app/Contents/Resources/build-info.json').read_bytes()
        self.run_clean(self.cleaner.builds)
        self.assertFalse((p/'build-info.json').exists())
        self.run_clean(self.cleaner.builds,True)
        self.assertEqual((p/'build-info.json').read_bytes(),data)
        self.assertFalse((p/'Checklist.app').exists())

    def test_conflicting_older_build_info_retains_app(self):
        p=self.capture(self.ids[2]);self.info(p/'Checklist.app',self.ids[2])
        self.run_clean(self.cleaner.builds,True)
        self.assertTrue((p/'Checklist.app').exists());self.assertTrue(self.cleaner.failed)

    def test_bounded_check_option_captures_evidence_and_destroys_even_on_failure(self):
        self.slot()
        with patch.object(sys,'argv',['test_instances.py','check','--slot','1','--destroy-after-check']), patch.object(slots,'check',side_effect=ValueError('failed check')), patch.object(slots,'destroy') as destroy:
            output=io.StringIO()
            with contextlib.redirect_stdout(output), self.assertRaisesRegex(ValueError,'failed check'): slots.main()
            destroy.assert_called_once_with(slots.paths(1))
            self.assertIn('Bounded check evidence:',output.getvalue())
        self.assertFalse((self.base/'.slot-1.lock').exists())

    def test_ordinary_check_keeps_slot_for_promotion(self):
        self.slot()
        with patch.object(sys,'argv',['test_instances.py','check','--slot','1']), patch.object(slots,'check') as check, patch.object(slots,'destroy') as destroy:
            slots.main();check.assert_called_once();destroy.assert_not_called()

    def test_post_install_runs_retirement_under_own_lease(self):
        captures=[self.capture(key) for key in self.ids]
        self.cleaner.apply=True
        def batch(paths):
            self.assertTrue((self.build/'.build-lock').exists())
            return self.move_batch(paths)
        self.cleaner.batch_mover=batch
        with patch.object(clean,'Cleaner',return_value=self.cleaner):
            with contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(clean.post_install(self.repo,captures[0]),0)
        self.assertEqual(len(self.moves),4)
        self.assertTrue((captures[0]/'source').exists());self.assertTrue((captures[1]/'source').exists())
        self.assertFalse((self.build/'.build-lock').exists())

    def test_shell_hook_returns_before_cleanup_and_logs_failure(self):
        result,capture,log=self.hook_run(" print('fixture release',flush=True)\n return 0",
                                         " print('fixture failure',flush=True)\n return 1", hold_build=True)
        try:
            self.assertEqual(result.returncode,0,result.stderr)
            self.assertIn('Build cleanup started in background',result.stdout)
            self.assertFalse((self.build/'.build-lock').exists())
            self.assertIn('fixture release',log.read_text())
            self.assertNotIn('fixture failure',log.read_text())
        finally:
            (capture/'allow-build-cleanup').touch()
        self.assert_cleanup_report(log, 'fixture failure')

    def assert_cleanup_report(self, log, message):
        deadline = time.monotonic() + 20
        while time.monotonic() < deadline and message not in log.read_text():
            time.sleep(0.05)
        self.assertIn(message, log.read_text())

    def hook_run(self,release_body,build_body=" return 0",*,hold_build=False):
        """Run the real hook source with a stub clean_builds.py. Returns the result, capture and log."""
        source=(ROOT/'script/build_and_run.sh').read_text()
        start=source.index('post_install_cleanup()');stop=source.index('# Interactive modes',start)
        helper=self.repo/'script';helper.mkdir(exist_ok=True)
        capture=self.build/self.ids[0];capture.mkdir(exist_ok=True)
        (self.build/'.build-lock').mkdir(exist_ok=True)
        if hold_build:
            build_body = (" gate = Path(capture)/'allow-build-cleanup'\n"
                          " deadline = time.monotonic() + 40\n"
                          " while not gate.exists():\n"
                          "  if time.monotonic() >= deadline: raise TimeoutError('fixture cleanup gate')\n"
                          "  time.sleep(0.05)\n" + build_body)
        (helper/'clean_builds.py').write_text("import os,sys,time\nfrom pathlib import Path\n"
            "def post_install_build(repo, capture):\n"+build_body+"\n"
            "def post_install_release(repo):\n"+release_body+"\n")
        result=subprocess.run(['/bin/bash','-c','set -euo pipefail\necho shell=$$\n'+source[start:stop]],env=dict(os.environ,
            ROOT_DIR=str(self.repo),BUILD_ROOT=str(self.build),CAPTURE_DIR=str(capture)),capture_output=True,text=True,timeout=30)
        return result,capture,capture/'post-install-cleanup.jsonl'

    def test_hook_release_runs_in_foreground_with_the_installer_as_parent(self):
        """CL-372: the release finishes before the hook returns, with the installer shell as its parent."""
        result,capture,log=self.hook_run(" print('parent=%d'%os.getppid(),flush=True)\n return 0",
                                         " print('build done',flush=True)\n return 0", hold_build=True)
        try:
            self.assertEqual(result.returncode,0,result.stderr)
            shell=next(l for l in result.stdout.splitlines() if l.startswith('shell='))[6:]
            text=log.read_text()
            self.assertIn('parent='+shell,text)
            self.assertNotIn('build done',text)
            self.assertLess(result.stdout.index('Build cleanup started in background'),
                            result.stdout.index('Post-install scratch cleanup finished'))
            self.assertFalse((self.build/'.build-lock').exists())
        finally:
            (capture/'allow-build-cleanup').touch()
        self.assert_cleanup_report(log, 'build done')

    def test_hook_source_keeps_nohup_off_the_release(self):
        source=(ROOT/'script/build_and_run.sh').read_text()
        start=source.index('post_install_cleanup()')
        body=source[start:source.index('# Interactive modes',start)]
        release=next(l for l in body.splitlines() if "<<'PYRELEASE'" in l)
        self.assertNotIn('nohup',release);self.assertFalse(release.rstrip().endswith('&'))
        self.assertLess(body.index('rmdir "$BUILD_ROOT/.build-lock"'),body.index("<<'PYCLEAN' &"))
        self.assertLess(body.index("<<'PYCLEAN' &"),body.index("<<'PYRELEASE'"))

    def test_hook_release_failure_or_skip_keeps_the_install_successful(self):
        for body,expected in ((" return 1",'cleanup incomplete'),(" return 2",'cleanup skipped'),
                              (" raise RuntimeError('fixture')",'cleanup incomplete'),(" sys.exit(70)",'cleanup incomplete')):
            with self.subTest(body=body):
                result,_,log=self.hook_run(body)
                self.assertEqual(result.returncode,0,result.stderr)
                self.assertIn(expected,result.stderr)
                self.assertIn('post_install_release', result.stderr)
                self.assertNotIn('clean_scratch.py --apply', result.stderr)
                if expected == 'cleanup skipped':
                    self.assertIn('CHECKLIST_SESSION_ID="$INSTALLING_SESSION_ID"', result.stderr)
        result,_,log=self.hook_run(" raise RuntimeError('fixture')")
        self.assertIn('RuntimeError: fixture',log.read_text())

    def test_hook_runs_release_when_the_lease_cannot_be_handed_back(self):
        lock=self.build/'.build-lock';lock.mkdir();(lock/'unexpected').write_text('retain')
        result,_,log=self.hook_run(" print('released',flush=True)\n return 0")
        self.assertEqual(result.returncode,0)
        self.assertIn('Warning: build cleanup',result.stderr)
        self.assertNotIn('started in background',result.stdout)
        self.assertIn('released',log.read_text())
        self.assertTrue(lock.exists())

    def test_post_install_steps_report_their_own_result(self):
        output=io.StringIO()
        with contextlib.redirect_stdout(output), patch.object(clean, 'native_session', return_value=None), \
             patch.object(clean, 'Cleaner', return_value=self.cleaner):
            self.assertEqual(clean.post_install_release(self.repo,release=lambda repo:2),2)
            self.assertEqual(clean.post_install_release(self.repo,release=lambda repo:(_ for _ in ()).throw(RuntimeError('fixture'))),1)
            self.assertEqual(clean.post_install_build(self.repo,self.build/'missing'),1)
        rows=[json.loads(l) for l in output.getvalue().splitlines() if l.startswith('{')]
        self.assertEqual([r['release_done']['status'] for r in rows if r.get('action')=='post_install_release'],['skipped','failed'])
        self.assertEqual(self.releases,[])  # the background step never runs the release
        self.assertEqual([r['build_cleanup']['status'] for r in rows if r.get('action')=='post_install_build'],['failed'])

    def test_shell_cleanup_lease_release_failure_keeps_install_successful(self):
        source=(ROOT/'script/build_and_run.sh').read_text()
        start=source.index('post_install_cleanup()');stop=source.index('# Interactive modes',start)
        capture=self.build/self.ids[0];capture.mkdir()
        lock=self.build/'.build-lock';lock.mkdir();(lock/'unexpected').write_text('retain')
        result=subprocess.run(['/bin/bash','-c','set -euo pipefail\n'+source[start:stop]],
            env=dict(os.environ,ROOT_DIR=str(self.repo),BUILD_ROOT=str(self.build),CAPTURE_DIR=str(capture)),
            capture_output=True,text=True)
        self.assertEqual(result.returncode,0)
        self.assertIn('Warning: build cleanup',result.stderr)
        self.assertNotIn('started in background',result.stdout)
        self.assertTrue(lock.exists())

    def test_readonly_capture_only_selected_root_gains_write(self):
        retained=self.capture(self.ids[0]); obsolete=self.capture(self.ids[2])
        roots=[retained/'source',obsolete/'source']
        for root in roots:
            (root/'nested').mkdir();(root/'nested/file').write_text('immutable')
            (root/'nested/file').chmod(0o444);(root/'nested').chmod(0o555);root.chmod(0o555)
        def restore():
            for root in [retained,obsolete,self.trash]:
                for path in root.rglob('*'):
                    if path.is_dir():path.chmod(0o755)
        self.addCleanup(restore)
        self.run_clean(self.cleaner.builds)
        self.assertEqual(stat.S_IMODE(roots[1].stat().st_mode),0o555)
        def batch(paths):
            self.assertEqual(stat.S_IMODE(roots[1].stat().st_mode),0o755)
            self.assertEqual(stat.S_IMODE((roots[1]/'nested').stat().st_mode),0o555)
            self.assertEqual(stat.S_IMODE(roots[0].stat().st_mode),0o555)
            return self.move_batch(paths)
        self.cleaner.batch_mover=batch
        self.run_clean(self.cleaner.builds,True)
        self.assertFalse(roots[1].exists())
        self.assertEqual(stat.S_IMODE(roots[0].stat().st_mode),0o555)

    def test_failed_move_restores_selected_root_permissions(self):
        obsolete=self.capture(self.ids[2]);root=obsolete/'source';root.chmod(0o555)
        self.addCleanup(lambda:root.chmod(0o755))
        self.cleaner.batch_mover=lambda paths:{p:ValueError('fixture failure') for p in paths}
        reports=self.run_clean(self.cleaner.builds,True)
        self.assertEqual(stat.S_IMODE(root.stat().st_mode),0o555)
        self.assertTrue(self.cleaner.failed);self.assertEqual(self.cleaner.moved,0)
        self.assertEqual(len([r for r in reports if r['action']=='kept_error']),4)

    def test_swiftpm_internal_links_retire_external_and_loop_links_report_path(self):
        internal=self.build/('swiftpm-'+'1'*20);internal.mkdir()
        (internal/'debug').mkdir();(internal/'debug/object').write_text('compiled')
        (internal/'relative').symlink_to('debug',target_is_directory=True)
        (internal/'absolute').symlink_to(internal/'debug/object')
        external=self.build/('swiftpm-'+'2'*20);external.mkdir()
        outside=external/'outside';outside.symlink_to(self.live,target_is_directory=True)
        loop=self.build/('swiftpm-'+'3'*20);loop.mkdir();(loop/'loop').symlink_to('loop')
        reports=self.run_clean(self.cleaner.builds,True)
        self.assertFalse(internal.exists());self.assertTrue(external.exists());self.assertTrue(loop.exists())
        self.assertTrue(any(str(outside) in r['reason'] for r in reports))
        self.assertTrue(any(str(loop/'loop') in r['reason'] for r in reports))
        self.assertTrue(self.live.exists())

    def test_batch_rechecks_processes_and_tree_before_any_move(self):
        p=self.capture(self.ids[2])
        with patch.object(self.cleaner,'process_reader',side_effect=[[],[p/'source/bytes']]) as reader:
            self.run_clean(self.cleaner.builds,True)
        self.assertEqual(reader.call_count,2);self.assertTrue((p/'source').exists())
        self.assertEqual(len(self.moves),0)

    def test_many_build_outputs_use_one_batch_and_two_process_observations(self):
        for n in range(100,130):self.capture(f'{n:064x}')
        with patch.object(self.cleaner,'batch_mover',side_effect=self.move_batch) as batch, \
             patch.object(self.cleaner,'process_reader',return_value=[]) as reader:
            reports=self.run_clean(self.cleaner.builds,True)
        batch.assert_called_once();self.assertEqual(len(batch.call_args.args[0]),120)
        self.assertEqual(reader.call_count,2)
        self.assertEqual(sum(r['action']=='trashed' for r in reports),120)

    def test_preview_many_items_resolves_each_candidate_once_and_reads_processes_once(self):
        for n in range(100,160):self.capture(f'{n:064x}')
        paths=[self.root/f'process-{n}' for n in range(3000)]
        resolved=Path.resolve;calls=0
        def resolve(path,*args,**kwargs):
            nonlocal calls
            calls+=1
            return resolved(path,*args,**kwargs)
        began=time.monotonic()
        with patch.object(Path,'resolve',resolve), \
             patch.object(self.cleaner,'process_reader',return_value=paths) as reader:
            reports=self.run_clean(self.cleaner.builds)
        self.assertEqual(reader.call_count,1);self.assertEqual(len(reports),240)
        self.assertLess(calls,10000)  # Regression was candidate count × process count.
        self.assertLess(time.monotonic()-began,10)
        self.assertEqual(self.moves,[])

    def test_native_batch_keeps_success_receipts_on_partial_failure(self):
        import retire_old_bundles as bundles
        a=self.root/'a';b=self.root/'b'
        records = [{'path': str(a), 'destination': str(self.trash/'a')},
                   {'path': str(b), 'error': 'b refused'}]
        result = subprocess.CompletedProcess([], 5, ''.join(json.dumps(row) + '\n' for row in records).encode(), b'')
        with patch.dict(os.environ,{},clear=True),patch.object(bundles.subprocess,'run',return_value=result) as run:
            outcomes=bundles.native_trash_many([a,b])
        self.assertEqual(outcomes[a],self.trash/'a');self.assertIsInstance(outcomes[b],ValueError)
        run.assert_called_once()
        self.assertEqual(run.call_args.args[0], ['/usr/bin/osascript', '-l', 'JavaScript', '-e',
                                                 bundles.TRASH_SCRIPT, str(a), str(b)])
        self.assertEqual(run.call_args.kwargs['timeout'],45)

    def test_native_batch_timeout_preserves_already_confirmed_destinations(self):
        import retire_old_bundles as bundles
        a=self.root/'a';b=self.root/'b'
        receipt = json.dumps({'path': str(a), 'destination': str(self.trash/'a')}).encode()
        timeout = subprocess.TimeoutExpired('osascript', 45, output=receipt + b'\n{"path":')
        with patch.dict(os.environ,{},clear=True),patch.object(bundles.subprocess,'run',side_effect=timeout):
            outcomes=bundles.native_trash_many([a,b])
        self.assertEqual(outcomes[a],self.trash/'a')
        self.assertIn('timed out',str(outcomes[b]))

    def test_failed_batch_process_refresh_reports_every_item_without_chmod(self):
        p=self.capture(self.ids[2]);root=p/'source';root.chmod(0o555)
        self.addCleanup(lambda:root.chmod(0o755))
        with patch.object(self.cleaner,'process_reader',side_effect=[[],ValueError('inspection incomplete')]):
            reports=self.run_clean(self.cleaner.builds,True)
        self.assertEqual(len(reports),4)
        self.assertTrue(all(r['action']=='kept_error' for r in reports))
        self.assertEqual(stat.S_IMODE(root.stat().st_mode),0o555)
        self.assertEqual(self.moves,[])

    def test_process_path_resolution_deduplicates_raw_observations(self):
        p=self.root/'open';lsof=subprocess.CompletedProcess([],0,f'n{p}\n'*1000,'')
        with patch.object(clean_scratch.subprocess,'run',return_value=lsof), \
             patch.object(clean_scratch.subprocess,'check_output',return_value=f'{p}\n'*1000), \
             patch.object(Path,'resolve',autospec=True,side_effect=lambda path:path) as resolve:
            self.assertEqual(clean_scratch.running_paths(),[p])
        self.assertEqual(resolve.call_count,1)

    def test_summary_reports_logical_trash_bytes(self):
        self.handin();self.run_clean(self.cleaner.evidence,True)
        output=io.StringIO()
        with contextlib.redirect_stdout(output):self.assertEqual(clean.finish(self.cleaner),0)
        report=json.loads(output.getvalue());self.assertGreater(report['bytes_removed'],0)
        self.assertIn('Trash',report['meaning'])

    # CL-359: canceled tickets retire evidence; a note records what it was.
    def test_evidence_notes_record_folder_size_hashes_attachments_before_move(self):
        import hashlib
        p = self.handin('integration-9/CL-1')
        (p/'files.json').write_text(json.dumps([{'ticket':'CL-1','path':'script/a.py'},{'ticket':'CL-1','path':'docs/b.md'}]))
        (p/'notes.md').write_text('Implementer: fixture'); (p/'report.md').write_text('report')
        kept = self.handin('integration-9/CL-2'); (kept/'files.json').write_text(json.dumps([{'ticket':'CL-2'}]))
        notes = self.root/'notes.jsonl'; posted = []
        self.cleaner.notes_path = notes
        self.cleaner.attachment_reader = lambda key: ['screenshot.png']
        self.cleaner.note_poster = lambda key, text: posted.append((key, text, p.exists()))
        self.run_clean(self.cleaner.evidence, True)
        self.assertFalse(p.exists()); self.assertTrue(kept.exists())
        self.assertEqual([(k, existed) for k, _, existed in posted], [('CL-1', True)])
        text = posted[0][1]
        self.assertIn('notes.md sha256 ' + hashlib.sha256(b'Implementer: fixture').hexdigest(), text)
        self.assertIn('report.md sha256 ' + hashlib.sha256(b'report').hexdigest(), text)
        for part in ['/'.join(['.local', 'evidence', 'integration-9', 'CL-1']), '4 files', 'screenshot.png', 'docs/b.md, script/a.py']:
            self.assertIn(part, text)
        rows = [json.loads(line) for line in notes.read_text().splitlines()]
        self.assertEqual([(r['ticket'], r['action'], r['posted']) for r in rows], [('CL-1', 'trashed', True)])
        self.assertGreater(rows[0]['bytes'], 0)

    def test_preview_writes_notes_without_posting_and_failed_post_retains_evidence(self):
        p = self.handin(); notes = self.root/'n.jsonl'; self.cleaner.notes_path = notes
        self.statuses['CL-1'] = 'canceled'
        self.run_clean(self.cleaner.evidence)
        self.assertTrue(p.exists())
        rows = [json.loads(line) for line in notes.read_text().splitlines()]
        self.assertEqual([(r['action'], r['posted']) for r in rows], [('eligible', False)])
        self.assertIn('Files attached to CL-1: not read', rows[0]['text'])
        def fail(key, text): raise subprocess.CalledProcessError(1, ['checklist', 'call', 'message_send'])
        self.cleaner.note_poster = fail; self.cleaner.note_cache = {}
        self.run_clean(self.cleaner.evidence, True)
        self.assertTrue(p.exists()); self.assertTrue(self.cleaner.failed)
        self.assertEqual(json.loads(notes.read_text())['action'], 'kept_error')

    def test_cli_note_poster_and_attachment_reader_calls(self):
        calls = []
        def run(command, **kwargs):
            self.assertEqual(kwargs['cwd'], self.repo)
            method, args = command[2], json.loads(command[3]); calls.append((method, args))
            data = {'task_get': {'key': 'CL-1', 'id': 'task-1'}, 'message_send': {'message_id': 'm'},
                    'attachment_list': {'attachments': [{'filename': 'b.png'}, {'name': 'a.log'}]}}[method]
            return subprocess.CompletedProcess(command, 0, json.dumps({'data': data}), '')
        with patch.object(clean.subprocess, 'run', side_effect=run):
            clean.note_poster(self.repo, Path('/CLI'), 'project')('CL-1', 'text')
            self.assertEqual(clean.attachment_reader(self.repo, Path('/CLI'), 'project')('CL-1'), ['a.log', 'b.png'])
        self.assertEqual([c[0] for c in calls], ['task_get', 'message_send', 'task_get', 'attachment_list'])
        self.assertEqual(calls[1][1], {'project_id': 'project', 'task_id': 'task-1', 'kind': 'note', 'body': 'text'})

    def test_post_notes_requires_apply_and_notes_file(self):
        for extra in [['--preview', '--post-notes', '--evidence-notes', 'x'], ['--apply', '--post-notes']]:
            with self.subTest(extra=extra), patch.object(sys, 'argv', ['clean_builds.py', *extra, '--only', 'evidence',
                    '--repo', str(self.repo), '--installed-app', str(self.installed)]), \
                 contextlib.redirect_stderr(io.StringIO()):
                with self.assertRaises(SystemExit) as error: clean.main()
                self.assertEqual(error.exception.code, 2)

    # CL-359 rework (P359b): every hand-in files.json shape seen under .local/evidence.
    SHAPES = {
        'list-ticket': [{'path': 'a.py', 'ticket': 'CL-1'}],
        'list-ticket-list': [{'path': 'a.py', 'ticket': ['CL-1']}],
        'list-tickets': [{'path': 'a.py', 'tickets': ['CL-1']}],
        'files-object': {'base': 'abc', 'files': [{'path': 'a.py', 'ticket': 'CL-1'}]},
        'files-object-no-ticket': {'base': 'abc', 'files': [{'path': 'a.py', 'base_sha256': None}]},
        'top-level-ticket': {'ticket': 'CL-1', 'changed': ['a.py'], 'sha256': {'a.py': 'f'}},
        'name-map': {'final-slot-1.json': {'sha256': 'f', 'bytes': 1}},
        'list-no-ticket': [{'path': 'a.py'}],
        'list-of-strings': ['a.py'],
        'empty-list': [],
    }

    def test_every_files_json_shape_reads_without_exceptions(self):
        expected = {name: ({'CL-1'}, 'files.json') for name in
                    ['list-ticket', 'list-ticket-list', 'list-tickets', 'files-object', 'top-level-ticket']}
        for name, data in self.SHAPES.items():
            for folder in ['integration-9/' + name + '-CL-1', 'integration-9/' + name]:
                with self.subTest(shape=name, folder=folder):
                    p = self.evidence / folder; p.mkdir(parents=True)
                    (p / 'files.json').write_text(json.dumps(data))
                    keys, basis, problems = clean.evidence_owners(p)
                    self.assertEqual(problems, [])
                    named = folder.endswith('CL-1')
                    if name in expected:
                        self.assertEqual(keys, {'CL-1'}); self.assertIn('files.json', basis)
                    elif named:
                        self.assertEqual(keys, {'CL-1'}); self.assertIn('folder name', basis)
                    else:
                        self.assertEqual((keys, basis), (set(), 'none'))
        # Nested file names add owners but never establish ownership alone.
        runner = self.evidence / 'integration-30/e2-abc'; runner.mkdir(parents=True)
        (runner / 'files.json').write_text(json.dumps(self.SHAPES['name-map'])); (runner / 'CL-1-task.json').write_text('{}')
        self.assertEqual(clean.evidence_owners(runner), (set(), 'none', []))
        wider = self.evidence / 'integration-31/CL-1'; wider.mkdir(parents=True)
        (wider / 'files.json').write_text('[{"path": "a"}]'); (wider / 'CL-2.log').write_text('log')
        self.assertEqual(clean.evidence_owners(wider)[:2],
                         ({'CL-1', 'CL-2'}, 'file names and folder name (1 files.json entries have no ticket key)'))
        shutil.rmtree(runner); shutil.rmtree(wider)
        reports = self.run_clean(self.cleaner.evidence)
        self.assertFalse(self.cleaner.failed)
        handins = {Path(r['path']).name: r for r in reports if r.get('kind') == 'evidence'}
        self.assertEqual(len(handins), 2 * len(self.SHAPES))
        for name in self.SHAPES:
            self.assertEqual(handins[name + '-CL-1']['action'], 'eligible', name)
            unowned = handins[name]
            self.assertEqual(unowned['action'], 'eligible' if name in expected else 'kept', name)
            if name not in expected: self.assertIn('unknown owner', unowned['reason'])

    def test_cleanup_json_receipts_and_ticket_rows(self):
        cases = {'cl173-timing': {'completed_at': 't', 'private_copies': []},
                 'cl173-timing-r4': [{'source': '/private/tmp/x', 'trash_exists': True}],
                 'pass1-enative': {'triage_key': 'CL-T102', 'tickets': [{'key': 'CL-1', 'status': 'Queued'}]},
                 'round': {'tickets': ['CL-1', 'CL-2']}}
        for name, data in cases.items():
            p = self.evidence / 'integration-22' / name; p.mkdir(parents=True)
            (p / 'cleanup.json').write_text(json.dumps(data))
        owners = {name: clean.evidence_owners(self.evidence / 'integration-22' / name) for name in cases}
        self.assertEqual(owners['cl173-timing'], (set(), 'none', []))
        self.assertEqual(owners['cl173-timing-r4'], (set(), 'none', []))
        self.assertEqual(owners['pass1-enative'][:2], ({'CL-1'}, 'cleanup.json'))
        self.assertEqual(owners['round'][0], {'CL-1', 'CL-2'})
        reports = {Path(r['path']).name: r for r in self.run_clean(self.cleaner.evidence) if r.get('kind') == 'evidence'}
        self.assertFalse(self.cleaner.failed)
        self.assertEqual(reports['pass1-enative']['action'], 'eligible')
        self.assertIn('open or unknown ticket status: CL-2', reports['round']['reason'])
        for name in ['cl173-timing', 'cl173-timing-r4']: self.assertIn('unknown owner', reports[name]['reason'])

    def test_folder_name_fallback_is_marked_in_the_note(self):
        p = self.handin('integration-10/CL-1-r1'); (p / 'files.json').write_text(json.dumps([{'path': 'a.py'}, {'path': 'b.py'}]))
        notes = self.root / 'notes.jsonl'; self.cleaner.notes_path = notes
        self.run_clean(self.cleaner.evidence)
        rows = [json.loads(line) for line in notes.read_text().splitlines()]
        self.assertEqual([(r['ticket'], r['action']) for r in rows], [('CL-1', 'eligible')])
        self.assertEqual(rows[0]['owner_basis'], 'folder name (2 files.json entries have no ticket key)')
        self.assertIn('Owner basis: folder name (2 files.json entries have no ticket key).', rows[0]['text'])
        self.assertIn('a.py, b.py', rows[0]['text'])

    def test_one_failed_folder_still_writes_notes_for_the_others(self):
        good = self.handin('integration-1/CL-1'); bad = self.handin('integration-2/CL-1')
        notes = self.root / 'notes.jsonl'; self.cleaner.notes_path = notes
        native = clean.inventory
        def inventory(path):
            if path == self.evidence / 'integration-2': raise PermissionError('fixture unreadable folder')
            return native(path)
        with patch.object(clean, 'inventory', side_effect=inventory):
            reports = self.run_clean(self.cleaner.evidence)
        self.assertTrue(self.cleaner.failed)
        self.assertEqual([r['action'] for r in reports if r['path'] == str(self.evidence / 'integration-2')], ['kept_error'])
        rows = [json.loads(line) for line in notes.read_text().splitlines()]
        self.assertEqual([(r['folder'], r['action']) for r in rows], [(str(good), 'eligible')])
        self.assertTrue(bad.exists())

    def test_preview_reads_all_ticket_statuses_in_one_batch(self):
        for name in ['CL-1', 'integration-3/CL-2', 'integration-4/CL-1-CL-2']: self.handin(name)
        calls = []
        def reader(keys): calls.append(sorted(keys)); return dict(self.statuses)
        self.cleaner.status_reader = reader
        self.run_clean(self.cleaner.evidence)
        self.assertEqual(calls, [['CL-1', 'CL-2']])
        # Apply rechecks each selected folder with a fresh read before the move.
        calls.clear(); self.run_clean(self.cleaner.evidence, True)
        self.assertEqual(calls, [['CL-1', 'CL-2'], ['CL-1']])
        self.assertFalse((self.evidence / 'CL-1').exists())

    def test_batched_status_failure_retains_every_handin_as_error(self):
        p = self.handin()
        def reader(keys): raise subprocess.CalledProcessError(1, ['checklist', 'call', 'task_list'])
        self.cleaner.status_reader = reader
        reports = self.run_clean(self.cleaner.evidence, True)
        self.assertTrue(p.exists()); self.assertTrue(self.cleaner.failed)
        self.assertIn('ticket status read failed', reports[-1]['reason'])

    def test_main_preview_exits_zero_with_old_shapes_and_writes_notes(self):
        for name, data in [('integration-5/CL-1', {'files': [{'ticket': 'CL-1', 'path': 'a'}]}),
                           ('integration-13/slot-disconnect', {'ticket': 'NEW', 'changed': ['a']}),
                           ('integration-26/CL-2-timing', [{'source': 'x'}])]:
            p = self.evidence / name; p.mkdir(parents=True); (p / 'files.json').write_text(json.dumps(data))
        status = self.root / 'status.json'; notes = self.root / 'notes.jsonl'
        status.write_text(json.dumps({'project_id': 'project', 'tasks': [{'key': 'CL-1', 'status_category': 'done'},
                                                                        {'key': 'CL-2', 'status_category': 'canceled'}]}))
        output = io.StringIO()
        with patch.object(sys, 'argv', ['clean_builds.py', '--preview', '--only', 'evidence', '--repo', str(self.repo),
                                        '--installed-app', str(self.installed), '--project-id', 'project',
                                        '--status-file', str(status), '--evidence-notes', str(notes), *self.cli_roots]), \
             patch.object(clean, 'storage_report'), contextlib.redirect_stdout(output):
            self.assertEqual(clean.main(), 0)
        rows = [json.loads(line) for line in notes.read_text().splitlines()]
        self.assertEqual(sorted((Path(r['folder']).name, r['owner_basis']) for r in rows),
                         [('CL-1', 'files.json, folder name'), ('CL-2-timing', 'folder name (1 files.json entries have no ticket key)')])
        self.assertIn('unknown owner', output.getvalue())

    def test_marked_slot_preview_needs_no_inventory(self):
        p = self.slot(); self.marker(p['folder'])
        with patch.object(clean, 'inventory', side_effect=AssertionError('inventory in preview')), \
             patch.object(clean, 'du_sizes', return_value={p['folder']: 4096}):
            reports = self.run_clean(self.cleaner.test_slots)
        self.assertEqual([(r['action'], r['bytes']) for r in reports], [('kept', 4096)])
        self.assertIn('persistent workspace marker', reports[0]['reason'])

    def test_background_sizes_cover_every_group_path(self):
        groups = {'evidence': [self.evidence], 'build': [self.build, self.root / 'missing']}
        sizer = clean.background_sizes(groups)
        totals = {label: sum(sizer(paths).values()) for label, paths in groups.items()}
        self.assertEqual(set(totals), {'evidence', 'build'}); self.assertGreater(totals['build'], 0)
        self.assertEqual(sizer([self.root / 'missing']), {})

class ReleaseDoneAfterInstallTests(unittest.TestCase):
    """CL-359 item 1: each install releases Done/canceled marks; open and running folders stay."""
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(dir='/private/tmp'); self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name).resolve()
        self.sessions = self.root/'sessions'; self.qualification = self.root/'qualification'; self.qualification.mkdir()
        self.scratch = self.sessions/'-Users-Checklist'/'installer'/'scratchpad'; self.scratch.mkdir(parents=True)

    def work(self, name, tickets, session='installer'):
        p = self.sessions/'-Users-Checklist'/session/'scratchpad'/name; p.mkdir(parents=True)
        clean_scratch.write_marker(p, session, 'package '+name, tickets=tickets)
        return p

    def release(self, environ, statuses):
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            result = clean.release_done(self.root, environ=environ, reader=lambda keys: {k: statuses.get(k) for k in keys},
                                        sessions_root=self.sessions, qualification_root=self.qualification)
        return result, [json.loads(l) for l in output.getvalue().splitlines()]

    def test_done_released_open_and_foreign_kept_running_folder_survives_apply(self):
        done=self.work('done', ['CL-1']); canceled=self.work('canceled', ['CL-3']); open_=self.work('open', ['CL-1','CL-2'])
        foreign=self.work('foreign', ['CL-1'], session='other')
        result, rows = self.release({'CODEX_THREAD_ID': 'installer'}, {'CL-1':'done','CL-2':'active','CL-3':'canceled'})
        self.assertEqual(result, 0)
        self.assertTrue(clean_scratch.ticket_released(done)); self.assertTrue(clean_scratch.ticket_released(canceled))
        self.assertFalse(clean_scratch.read_marker(open_)['released'])
        self.assertFalse(clean_scratch.read_marker(foreign)['released'])
        self.assertIn('open or unknown ticket status: CL-2', {r.get('reason') for r in rows})
        # The release only changes markers; the next apply still keeps a folder a process uses.
        decision = clean_scratch.plan(done, 'session', set(), [done], 'a'*64, now=time.time()+7200)
        self.assertIn('running process', decision['reason'])

    def test_claude_code_session_alone_releases(self):
        """CL-359 review 40f793e6: Claude Code exports only CLAUDE_CODE_SESSION_ID."""
        done = self.work('done', ['CL-1'], session='installer')
        result, rows = self.release({'CLAUDE_CODE_SESSION_ID': 'installer'}, {'CL-1': 'done'})
        self.assertEqual(result, 0)
        self.assertTrue(clean_scratch.ticket_released(done))
        self.assertEqual(clean_scratch.native_session({'CLAUDE_CODE_SESSION_ID': 'installer'}), 'installer')

    def test_post_install_applies_the_release_in_the_same_hook_and_reports_retained_folders(self):
        done = self.work('done', ['CL-1'])
        kept = self.work('open', ['CL-2'])
        foreign = self.work('foreign', ['CL-1'], session='other')
        for folder in (done, kept, foreign):
            (folder / 'payload').write_bytes(b'scratch bytes' * 4096)
        trash = self.root / 'Trash'
        trash.mkdir()
        installed = self.root / 'installed-info.json'
        installed.write_text(json.dumps({'source_fingerprint': 'a' * 64}))
        installer_repo = self.root / 'installing-checkout'
        installer_repo.mkdir()
        project_id = '00000000-0000-0000-0000-000000000151'
        done_id = '00000000-0000-0000-0000-000000000152'
        held_id = '00000000-0000-0000-0000-000000000153'
        for folder, key, ticket in ((done, 'CL-1', done_id), (kept, 'CL-2', held_id)):
            clean_scratch.write_marker(folder, 'installer', 'package', tickets=[key],
                                       ticket_binding={'project_id': project_id, 'tickets': {key: ticket}})
        old = max(max(stamp[4:6]) for stamp in clean_scratch.inventory(done).values()) / 1e9
        output = io.StringIO()
        commands = []
        real_clean = clean_scratch.clean
        real_popen = subprocess.Popen

        statuses = {'CL-1': {'project_id': project_id, 'id': done_id, 'status_category': 'done'},
                    'CL-2': {'project_id': project_id, 'id': held_id, 'status_category': 'active'}}

        def read_status(keys):
            return {key: statuses[key] for key in keys}

        def release(repo):
            return clean_scratch.release_finished([done, kept], 'installer', read_status, installing=True)

        def fixture_process(command, **kwargs):
            if command[0] != sys.executable:
                return real_popen(command, **kwargs)
            commands.append(command)
            if '--apply' in command:
                self.assertEqual(command[command.index('--session-id') + 1], 'installer')
                self.assertIn('--installing-session', command)
                self.assertNotIn('--include-released', command)
                self.assertTrue(clean_scratch.ticket_released(done))
                after = (done / clean_scratch.WORKSPACE_MARKER).stat().st_ctime_ns / 1e9
                clock = lambda: (old + after) / 2 + clean_scratch.QUIET_SECONDS
                with patch.object(sys, 'argv', command[1:]), \
                     patch.object(clean_scratch, 'git_objects', return_value=set()), \
                     patch.object(clean_scratch, 'cli_status_reader', return_value=read_status), \
                     patch.object(clean_scratch, 'clean',
                                  side_effect=lambda *a, **kw: real_clean(*a, **kw, clock=clock,
                                                                        process_reader=lambda: [])), \
                     patch.object(sys, 'stdin', io.StringIO(json.dumps({
                         str(done): clean_scratch.install_release_stamp(done)}))), \
                     contextlib.redirect_stdout(io.StringIO()) as child_output:
                    status = clean_scratch.main()
                completed = child_output.getvalue()
            elif 'session_storage' in command[2]:
                status = 0
                completed = '\n'.join(json.dumps(row) for row in (
                    {'action': 'scratch_reconcile', 'moves': [], 'unresolved': []},
                    {'action': 'source_absence', str(done): not done.exists()},
                    {'action': 'scratch_size', **clean_scratch.session_storage(self.sessions, 'installer')},
                ))
            else:
                self.assertIn('trash_usage', command[2])
                status = 0
                completed = json.dumps(clean_scratch.trash_usage())
            child = MagicMock(returncode=status)
            child.communicate.return_value = (completed, '')
            return contextlib.nullcontext(child)

        with patch.dict(os.environ, CODEX_THREAD_ID='installer', CHECKLIST_TRASH_DIR=str(trash)), \
             patch.object(clean_scratch.publication, 'publication_path', return_value=self.root / 'lock'), \
             patch.object(clean_scratch, 'LARGE_FOLDER_BYTES', 1024), \
             patch.object(clean, 'release_workspace', return_value=self.root), \
             patch.object(clean.subprocess, 'Popen', side_effect=fixture_process), \
             contextlib.redirect_stdout(output):
            status = clean.post_install_release(installer_repo, release=release, sessions_root=self.sessions,
                                                qualification_root=self.qualification, installed_info=installed)

        self.assertEqual(status, 0)
        self.assertEqual(len(commands), 3)
        report = json.loads(output.getvalue())
        self.assertEqual(report['release_done']['status'], 'ok')
        self.assertEqual(report['scratch_apply']['status'], 'ok')
        self.assertGreater(report['moved_bytes'], 0)
        self.assertGreater(report['trash_bytes'], 0)
        move, = report['scratch_moves']
        self.assertEqual(move['source'], str(done))
        self.assertTrue(move['source_absent'])
        self.assertFalse(done.exists())
        self.assertTrue((Path(move['trash']) / 'payload').is_file())
        retained, = report['retained']
        self.assertEqual(retained['path'], str(kept))
        self.assertEqual(retained['reason'], 'open or unknown ticket status: CL-2')
        self.assertTrue(foreign.exists())

    def test_post_install_times_out_apply_but_sizes_remaining_scratch(self):
        kept = self.work('waiting', ['CL-1'])
        output = io.StringIO()
        apply, size, trash = MagicMock(pid=1234), MagicMock(returncode=0), MagicMock(returncode=0)
        trash.communicate.return_value = ('{"trash_bytes":0}', '')
        apply.communicate.side_effect = [subprocess.TimeoutExpired('scratch apply', 1), ('', '')]
        size.communicate.return_value = (json.dumps(
            {'action': 'scratch_size', 'complete': True, 'session_scratch_bytes': 51 * 10**9, 'trash_bytes': 0,
             'folders': [{'path': str(kept), 'bytes': 51 * 10**9, 'reason': None}]}), '')
        with patch.dict(os.environ, CODEX_THREAD_ID='installer'), \
             patch.object(clean, 'release_workspace', return_value=self.root), \
             patch.object(clean.subprocess, 'Popen',
                          side_effect=[contextlib.nullcontext(apply), contextlib.nullcontext(size),
                                       contextlib.nullcontext(trash)]), \
             patch.object(os, 'killpg') as kill, contextlib.redirect_stdout(output):
            status = clean.post_install_release(self.root, release=lambda repo: 0,
                                                sessions_root=self.sessions, qualification_root=self.qualification,
                                                apply_timeout=1, report_timeout=2)
        self.assertEqual(status, 1)
        kill.assert_called_once()
        apply.communicate.assert_any_call(timeout=1, input='{}')
        self.assertEqual(size.communicate.call_args.kwargs['timeout'], 2)
        report = json.loads(output.getvalue())
        self.assertEqual(report['scratch_apply']['status'], 'timed_out')
        self.assertTrue(report['over_budget'])
        self.assertIn('time limit', report['retained'][0]['reason'])
        self.assertTrue(kept.exists())

    def test_missing_session_skips_and_status_failure_reports(self):
        self.work('done', ['CL-1'])
        errors = io.StringIO()
        with contextlib.redirect_stderr(errors):
            result, rows = self.release({}, {})
        self.assertEqual((result, rows[0]['status']), (2, 'skipped'))
        self.assertIn('POST-INSTALL RELEASE SKIPPED', errors.getvalue())
        output = io.StringIO()
        clock = [0.0]
        readiness = clean.ServiceReadiness(clock=lambda: clock[0],
                                           sleep=lambda seconds: clock.__setitem__(0, clock[0] + seconds))
        with contextlib.redirect_stdout(output), patch.object(clean, 'ServiceReadiness', return_value=readiness):
            result = clean.release_done(self.root, environ={'CODEX_THREAD_ID': 'installer'},
                                        reader=lambda keys: (_ for _ in ()).throw(ValueError('service restarting')),
                                        sessions_root=self.sessions, qualification_root=self.qualification)
        self.assertEqual(result, 1)
        self.assertFalse(clean_scratch.read_marker(self.scratch/'done')['released'])



class PostInstallReviewBlockerTests(unittest.TestCase):
    setUp = ReleaseDoneAfterInstallTests.setUp
    work = ReleaseDoneAfterInstallTests.work

    def isolate_trash(self):
        fake_home = self.root / 'fixture-home'
        trash = self.root / 'Trash'
        trash.mkdir()
        environment = {
            'HOME': str(fake_home),
            'CODEX_THREAD_ID': 'installer',
            'CHECKLIST_TRASH_DIR': str(trash),
        }
        self.enterContext(patch.dict(os.environ, environment))
        return trash

    def test_b1_install_child_borrows_promotion_lock_and_renames_quiet_released_workspace(self):
        trash = self.isolate_trash()
        done = self.work('already-released', None)
        (done / 'work.md').write_text('finished fixture')
        marker = clean_scratch.write_marker(done, 'installer', release=True)
        marker['release_origin'] = 'owner'
        (done / clean_scratch.WORKSPACE_MARKER).write_text(json.dumps(marker))
        repo = self.root / 'installer-repo'
        subprocess.run(['git', 'init', '-q', str(repo)], capture_output=True, check=True, timeout=10)
        installed = self.root / 'installed.json'
        installed.write_text(json.dumps({'source_fingerprint': 'a' * 64}))
        output = io.StringIO()
        real_popen = subprocess.Popen

        def fixture_apply(command, **kwargs):
            if '--apply' in command:
                # Keep the actual subprocess, publication lock and native rename.
                # The fixture clock supplies quiet time without a real wait.
                bootstrap = """
import sys, time
from pathlib import Path
sys.path.insert(0, str(Path(sys.argv[1]).parent))
import clean_scratch as c
sys.argv = sys.argv[1:]
clean = c.clean
c.clean = lambda *args, **kwargs: clean(
    *args, **kwargs, clock=lambda: time.time() + 7200, process_reader=lambda: [])
sys.exit(c.main())
"""
                command = [sys.executable, '-c', bootstrap, *command[1:]]
            return real_popen(command, **kwargs)

        def release(_repo):
            stamp = clean_scratch.path_stamp(done)
            authority = {
                'root_id': [stamp[0], stamp[1], stamp[6]],
                'marker_stamp': list(clean_scratch.path_stamp(done / clean_scratch.WORKSPACE_MARKER)),
            }
            print(json.dumps({'path': str(done), 'action': 'already_released', 'authority': authority}))
            return 0

        with clean_scratch.publication_lock('test slot promote fixture') as fd, \
             patch.dict(os.environ, {clean_scratch.publication.INHERITED_FD: str(fd)}), \
             patch.object(clean.subprocess, 'Popen', side_effect=fixture_apply), \
             contextlib.redirect_stdout(output):
            status = clean.post_install_release(
                repo, release=release, sessions_root=self.sessions, qualification_root=self.qualification,
                installed_info=installed, apply_timeout=12, report_timeout=12)

        report = json.loads(output.getvalue())
        self.assertEqual(report['scratch_apply']['status'], 'ok', f'entry {status}: {report!r}')
        self.assertEqual(status, 0)
        self.assertFalse(done.exists())
        move, = report['scratch_moves']
        self.assertTrue(move['source_absent'])
        self.assertGreaterEqual(move['residual_window_ms'], 0)
        self.assertGreaterEqual(move['final_gate_ms'], move['residual_window_ms'])
        self.assertEqual((Path(move['trash']) / 'work.md').read_text(), 'finished fixture')
        self.assertEqual(Path(move['trash']).parent, trash)


    def test_b1_shell_passes_promotion_descriptor_only_to_foreground(self):
        trash = self.isolate_trash()
        repo = self.root / 'repo'
        helpers = repo / 'script'
        helpers.mkdir(parents=True)
        build = repo / '.local/build'
        capture = build / ('a' * 64)
        capture.mkdir(parents=True)
        (build / '.build-lock').mkdir()
        obsolete = capture / 'obsolete'
        obsolete.mkdir()
        (obsolete / 'payload').write_bytes(b'b' * 4096)
        destination = trash / 'build-move'
        helpers.joinpath('clean_builds.py').write_text("""
import json, os
from pathlib import Path
def post_install_build(repo, capture):
    assert 'CHECKLIST_PUBLICATION_FD' not in os.environ
    source, trash = Path(capture) / 'obsolete', Path(os.environ['FIXTURE_BUILD_TRASH'])
    source.rename(trash)
    print(json.dumps({'path': str(source), 'trash': str(trash), 'action': 'trashed'}))
    return 0
def post_install_release(repo):
    fd = int(os.environ['CHECKLIST_PUBLICATION_FD'])
    current = os.fstat(fd)
    expected = Path(os.environ['FIXTURE_PUBLICATION_PATH']).stat()
    assert (current.st_dev, current.st_ino) == (expected.st_dev, expected.st_ino)
    log = Path(os.environ['CHECKLIST_POST_INSTALL_CLEANUP_LOG']).read_text().splitlines()
    assert "bundle attempt " + os.environ['CHECKLIST_POST_INSTALL_CLEANUP_ATTEMPT'] in log
    print('foreground verified the promotion descriptor')
    return 0
""")
        helpers.joinpath('retire_old_bundles.py').write_text("""
import os
from pathlib import Path
descriptor = os.fstat(int(os.environ['CHECKLIST_PUBLICATION_FD']))
publication = Path(os.environ['FIXTURE_PUBLICATION_PATH']).stat()
assert (descriptor.st_dev, descriptor.st_ino) == (publication.st_dev, publication.st_ino)
with open(os.environ['CHECKLIST_POST_INSTALL_CLEANUP_LOG'], 'a') as log:
    print("bundle attempt " + os.environ['CHECKLIST_POST_INSTALL_CLEANUP_ATTEMPT'], file=log)
""")
        source = (ROOT / 'script/build_and_run.sh').read_text()
        lock_helper = source[source.index('publication_release() {'):
                             source.index('# Only generated output')]
        start = source.index('post_install_cleanup() {')
        install_tail = source[source.index('POST_INSTALL_CLEANUP_ATTEMPT='):start]
        self.assertIn('retire_old_bundles.py" --after-install', install_tail)
        self.assertNotIn('\npublication_release\n', install_tail)
        hook = source[start:source.index('# Interactive modes', start)]
        code = """set -euo pipefail
PUBLICATION_FD="$CHECKLIST_PUBLICATION_FD"
PREVIOUS=""
rmdir() { mv "$1" "$1-released"; }
""" + lock_helper + install_tail + hook + "\nwait"
        with clean_scratch.publication_lock('fixture promotion shell') as fd:
            result = subprocess.run(
                ['/bin/bash', '-c', code], capture_output=True, text=True, check=True,
                pass_fds=(fd,), timeout=15, env=dict(os.environ, CHECKLIST_PUBLICATION_FD=str(fd),
                    ROOT_DIR=str(repo), BUILD_ROOT=str(build), CAPTURE_DIR=str(capture),
                    FIXTURE_BUILD_TRASH=str(destination),
                    FIXTURE_PUBLICATION_PATH=str(clean_scratch.publication.publication_path())))

        self.assertIn('scratch cleanup finished', result.stdout)
        log = (capture / 'post-install-cleanup.jsonl').read_text().splitlines()
        self.assertIn('foreground verified the promotion descriptor', log)
        receipt, = [json.loads(line) for line in log if '"action": "trashed"' in line]
        self.assertEqual(receipt['trash_identity'],
                         clean_scratch.stage_identity(clean_scratch.path_stamp(destination)))
        self.assertEqual(receipt['trash_parent_identity'],
                         clean_scratch.stage_parent_identity(clean_scratch.path_stamp(destination.parent)))
        self.assertFalse(obsolete.exists())
        self.assertEqual((destination / 'payload').read_bytes(), b'b' * 4096)

    def test_b9_post_install_build_and_scratch_destinations_are_measured_at_current_size(self):
        trash = self.isolate_trash()
        build = self.root / 'repo/.local/build'
        capture = build / ('c' * 64)
        capture.mkdir(parents=True)
        build_destination = trash / 'old-build'
        build_destination.mkdir()
        (build_destination / 'payload').write_bytes(b'b' * 10000)
        (capture / 'post-install-cleanup.jsonl').write_text(json.dumps({
            'action': 'trashed', 'kind': 'build', 'path': str(capture / 'source'),
            'trash': str(build_destination), 'bytes': 10**10,
            'trash_identity': clean_scratch.stage_identity(clean_scratch.path_stamp(build_destination)),
        }) + '\n')

        moved = self.root / 'scratch-fixture'
        moved.mkdir()
        (moved / 'payload').write_bytes(b's' * 10000)
        mover = clean_scratch.ScratchTrash()
        stamp = clean_scratch.path_stamp(moved)
        destination = mover.prepare(moved, stamp)
        staging = clean_scratch.staging_name(moved, 'c' * 32)
        staged = moved.with_name(staging)
        clean_scratch.stage_records_path().parent.mkdir(parents=True, exist_ok=True)
        clean_scratch.write_stage_records([(moved, staged, stamp, destination)], {moved: 10**10})
        mover.rename_exclusive(moved, staged)
        mover.rename_exclusive(staged, destination)
        expected = sum(clean_scratch.du_sizes([build_destination, destination], strict=True).values())

        with contextlib.redirect_stdout(io.StringIO()):
            report = clean_scratch.storage_report({'build': [build]}, 10**12)

        self.assertEqual(report['trash_bytes'], expected)
        self.assertEqual(report['trash_unverified_bytes'], 0)

    def test_b10_release_enumeration_and_marker_writes_share_a_hard_bound(self):
        self.isolate_trash()
        output = io.StringIO()
        release = MagicMock(pid=1234)
        release.communicate.side_effect = [subprocess.TimeoutExpired('release', 1), ('', '')]
        ready = MagicMock(returncode=0)
        ready.communicate.return_value = (json.dumps({
            'complete': True, 'session_scratch_bytes': 0, 'trash_bytes': 0, 'folders': [],
            'action': 'scratch_size',
        }), '')

        def fixture_process(command, **kwargs):
            is_release = len(command) > 2 and command[1] == '-c' and 'release_phase' in command[2]
            return contextlib.nullcontext(release if is_release else ready)

        with patch.object(clean, 'release_done', return_value=0), \
             patch.object(clean.subprocess, 'Popen', side_effect=fixture_process), \
             patch.object(os, 'killpg'), contextlib.redirect_stdout(output):
            status = clean.post_install_release(
                self.root, sessions_root=self.sessions, qualification_root=self.qualification,
                apply_timeout=3, report_timeout=3)

        report = json.loads(output.getvalue())
        self.assertEqual(report['release_done']['status'], 'timed_out')
        self.assertEqual(status, 1)

    def test_b10_native_move_after_intent_is_reconciled_when_size_inspection_fails(self):
        trash = self.isolate_trash()
        done = self.work('interrupted-at-trash-sync', ['CL-1'])
        payload = b'move returned before stdout reached the parent'
        (done / 'payload').write_bytes(payload)
        output = io.StringIO()
        journal = clean_scratch.stage_records_path()
        journal.parent.mkdir(parents=True)
        real_popen = subprocess.Popen

        def fixture_process(command, **kwargs):
            if '--apply' in command:
                mover = clean_scratch.ScratchTrash()
                stamp = clean_scratch.path_stamp(done)
                destination = mover.prepare(done, stamp)
                nonce = 'b' * 32
                staged = done.with_name(clean_scratch.staging_name(done, nonce))
                # The real child already made this intent durable before the
                # simulated kernel stop at the next Trash sync.
                run_id = (kwargs.get('env') or os.environ).get('CHECKLIST_SCRATCH_APPLY_RUN_ID', 'fixture')
                clean_scratch.append_stage_journal([{
                    'version': 2, 'nonce': nonce, 'state': 'written', 'name': staged.name,
                    'source': str(done), 'path': str(staged), 'destination': str(destination),
                    'identity': clean_scratch.stage_identity(stamp),
                    'source_parent': clean_scratch.stage_parent_identity(clean_scratch.path_stamp(done.parent)),
                    'destination_parent': clean_scratch.stage_parent_identity(
                        clean_scratch.path_stamp(destination.parent)),
                    'allocated_bytes': 4096, 'logical_bytes': len(payload), 'run_id': run_id,
                }])
                mover.rename_exclusive(done, staged)
                mover.rename_exclusive(staged, destination)
                child = MagicMock(pid=1234)
                child.communicate.side_effect = [subprocess.TimeoutExpired('apply', 1), ('', '')]
                return contextlib.nullcontext(child)
            if command[0] == sys.executable and command[1] == '-c' and 'session_storage' in command[2]:
                bootstrap = """
import sys
sys.path.insert(0, sys.argv[1])
import clean_scratch
def unavailable(*args, **kwargs):
    raise PermissionError('fixture retained size unavailable')
clean_scratch.session_storage = unavailable
"""
                command = [*command[:2], bootstrap + command[2], *command[3:]]
            return real_popen(command, **kwargs)

        with patch.object(clean.subprocess, 'Popen', side_effect=fixture_process), \
             patch.object(os, 'killpg'), contextlib.redirect_stdout(output):
            status = clean.post_install_release(
                self.root, release=lambda _repo: 0, sessions_root=self.sessions,
                qualification_root=self.qualification, apply_timeout=3, report_timeout=8)

        report = json.loads(output.getvalue())
        self.assertEqual(report['moved_bytes'], len(payload), report)
        move, = report['scratch_moves']
        self.assertTrue(move['source_absent'])
        self.assertTrue(move['reconciled_from_journal'])
        self.assertIsNone(move['final_gate_ms'])
        self.assertIsNone(move['residual_window_ms'])
        self.assertEqual((Path(move['trash']) / 'payload').read_bytes(), payload)
        self.assertEqual(Path(move['trash']).parent, trash)
        self.assertEqual(report['scratch_size']['status'], 'failed')
        self.assertFalse(report['retained_complete'])
        self.assertIsNone(report['over_budget'])
        self.assertIsNotNone(report['trash_bytes'])
        self.assertEqual(status, 1)



class PostInstallCoverageTests(unittest.TestCase):
    setUp = ReleaseDoneAfterInstallTests.setUp
    work = ReleaseDoneAfterInstallTests.work
    isolate_trash = PostInstallReviewBlockerTests.isolate_trash

    def test_c9_alternate_capture_counts_current_same_install_bundle_and_build_allocations(self):
        trash = self.isolate_trash()
        repo = self.root / 'installer'
        repo.mkdir()
        build = self.root / 'alternate/.local/build'
        capture = build / ('a' * 64)
        capture.mkdir(parents=True)
        destination = trash / 'obsolete-output'
        destination.mkdir()
        (destination / 'payload').write_bytes(b'build' * 3000)
        misplaced = self.root / 'not-trash'
        misplaced.mkdir()
        (misplaced / 'payload').write_bytes(b'outside-trash' * 20_000)
        applications = self.root / 'Applications'
        applications.mkdir()
        obsolete_bundle = applications / '.Checklist-previous-20260101T000000Z-9.app'
        obsolete_bundle.mkdir()
        (obsolete_bundle / 'payload').write_bytes(b'old bundle' * 20_000)
        log = capture / 'post-install-cleanup.jsonl'
        attempt = 'fixture-install'
        rows = []
        for path in (destination, misplaced):
            rows.append({'action': 'trashed', 'kind': 'build', 'path': str(capture / path.name),
                         'trash': str(path), 'bytes': 10**10,
                         'trash_identity': clean_scratch.stage_identity(clean_scratch.path_stamp(path)),
                         'trash_parent_identity': clean_scratch.stage_parent_identity(
                             clean_scratch.path_stamp(path.parent))})
        rows.append({'action': 'post_install_build_finished', 'attempt': attempt, 'status': 0})
        log.write_text(''.join(json.dumps(row) + '\n' for row in rows))
        result = subprocess.run(
            [sys.executable, str(ROOT / 'script/retire_old_bundles.py'), '--after-install',
             '--keep', '', '--applications-root', str(applications)],
            env=dict(os.environ, CHECKLIST_POST_INSTALL_CLEANUP_LOG=str(log),
                     CHECKLIST_POST_INSTALL_CLEANUP_ATTEMPT=attempt),
            capture_output=True, text=True, timeout=15, check=True)
        self.assertIn('moved: ', result.stdout)
        retired, = trash.glob('.Checklist-*.app')
        self.assertFalse(obsolete_bundle.exists())
        receipts = [json.loads(line) for line in log.read_text().splitlines()]
        receipt, = [row for row in receipts if row['action'] == 'post_install_bundle_trashed']
        self.assertEqual(receipt['attempt'], attempt)
        self.assertEqual(receipt['path'], str(obsolete_bundle))
        self.assertEqual(receipt['trash'], str(retired))
        self.assertEqual(receipt['trash_identity'], clean_scratch.stage_identity(clean_scratch.path_stamp(retired)))
        self.assertEqual(receipt['trash_parent_identity'],
                         clean_scratch.stage_parent_identity(clean_scratch.path_stamp(trash)))
        self.assertIn({'action': 'post_install_bundle_finished', 'attempt': attempt, 'status': 0},
                      receipts)
        expected = clean_scratch.du_sizes([destination, retired], strict=True)
        output = io.StringIO()
        real_popen = subprocess.Popen

        def fixture_process(command, **kwargs):
            if '--apply' in command:
                child = MagicMock(returncode=0)
                child.communicate.return_value = ('', '')
                return contextlib.nullcontext(child)
            return real_popen(command, **kwargs)

        with patch.dict(os.environ, CHECKLIST_POST_INSTALL_CLEANUP_LOG=str(log),
                        CHECKLIST_POST_INSTALL_CLEANUP_ATTEMPT=attempt), \
             patch.object(clean.subprocess, 'Popen', side_effect=fixture_process), \
             contextlib.redirect_stdout(output):
            clean.post_install_release(repo, release=lambda _: 0, sessions_root=self.sessions,
                                       qualification_root=self.qualification, report_timeout=8)

        report = json.loads(output.getvalue())
        self.assertEqual(report['trash_bytes'], sum(expected.values()), report)
        self.assertEqual(report['trash_verified_bytes'], sum(expected.values()), report)
        coverage = report['trash_coverage']
        self.assertEqual(coverage['uncovered_routes'], [])
        self.assertEqual(coverage['current_usage'], 'partial')
        self.assertEqual(report['trash_unverified_bytes'], 0)

        retired.rename(self.root / 'restored-by-owner.app')
        retired.mkdir()
        (retired / 'unrelated').write_bytes(b'unrelated' * 20_000)
        usage = clean_scratch.trash_usage([build], cleanup_log=log, cleanup_attempt=attempt)
        self.assertEqual(usage['trash_bytes'], expected[destination])

    def test_r6_replaced_trash_parent_keeps_its_receipt_historical(self):
        trash = self.isolate_trash()
        build = self.root / 'installer/.local/build'
        capture = build / ('f' * 64)
        capture.mkdir(parents=True)
        log = capture / 'post-install-cleanup.jsonl'
        destination = trash / 'same-item'
        destination.mkdir()
        (destination / 'payload').write_bytes(b'payload' * 3000)
        logical = 10**9
        log.write_text(json.dumps({
            'action': 'trashed', 'path': str(capture / 'obsolete'), 'trash': str(destination),
            'trash_identity': clean_scratch.stage_identity(clean_scratch.path_stamp(destination)),
            'trash_parent_identity': clean_scratch.stage_parent_identity(clean_scratch.path_stamp(trash)),
            'bytes': logical,
        }) + '\n')
        renamed_trash = trash.rename(self.root / 'old-trash')
        trash.mkdir()
        (renamed_trash / destination.name).rename(destination)

        usage = clean_scratch.trash_usage([build], cleanup_log=log)

        self.assertIsNone(usage['trash_bytes'])
        self.assertEqual(usage['trash_verified_bytes'], 0)
        self.assertEqual(usage['trash_unverified_logical_bytes'], logical)
        self.assertEqual(usage['trash_coverage']['current_usage'], 'unknown')
        self.assertEqual(usage['trash_unknown_entries'], 1)

    def test_r7_failed_lease_handback_keeps_success_through_real_exit_trap(self):
        repo = self.root / 'installer'
        helpers = repo / 'script'
        helpers.mkdir(parents=True)
        build = repo / '.local/build'
        capture = build / ('b' * 64)
        capture.mkdir(parents=True)
        lock = build / '.build-lock'
        lock.mkdir()
        evidence = lock / 'unexpected'
        evidence.write_text('preserve fixture lock')
        helpers.joinpath('clean_builds.py').write_text(
            'def post_install_release(repo):\n    raise TimeoutError("fixture cleanup failure")\n')
        source = (ROOT / 'script/build_and_run.sh').read_text()
        exit_trap = source[source.index('cleanup() {'):source.index('TIMING_FILE="$(mktemp')]
        start = source.index('post_install_cleanup() {')
        hook = source[start:source.index('# Interactive modes', start)]
        code = """set -euo pipefail
STAGE_ASSEMBLY='' VERIFICATION_RECEIPT='' TIMING_FILE='' INCOMING='' PUBLICATION_FD=''
BUILD_LOCK_OWNED=1
rmdir() { [ -f "$1/unexpected" ] && return 1; return 2; }
""" + exit_trap + '\necho "Installed successfully"\n' + hook
        result = subprocess.run(['/bin/bash', '-c', code], capture_output=True, text=True, timeout=8,
                                env=dict(os.environ, ROOT_DIR=str(repo), BUILD_ROOT=str(build),
                                         CAPTURE_DIR=str(capture), CHECKLIST_PUBLICATION_FD=''))
        self.assertEqual(result.returncode, 0, (result.stdout, result.stderr))
        self.assertIn('Installed successfully', result.stdout)
        self.assertIn('Warning: build cleanup', result.stderr)
        self.assertIn('scratch cleanup incomplete', result.stderr)
        self.assertNotIn('Cleanup failed to release build lock', result.stderr)
        self.assertEqual(evidence.read_text(), 'preserve fixture lock')

    def test_c10_timing_cleanup_refusal_preserves_only_verified_install_success(self):
        build = self.root / '.local/build'
        build.mkdir(parents=True)
        timing = build / 'timing.fixture'
        timing.write_text('preserve timing after refusal')
        source = (ROOT / 'script/build_and_run.sh').read_text()
        initialize = source[source.index('BUILD_LOCK_OWNED=1'):source.index('publication_acquire() {')]
        exit_trap = source[source.index('cleanup() {'):source.index('TIMING_FILE="$(mktemp')]
        start = source.index('# Installed verification is mandatory')
        verify = source[start:source.index('phase stop install', start)]
        code = 'set -euo pipefail\n' + initialize + """
BUILD_LOCK_OWNED=0
rm() { [ "$#" = 2 ] && [ "$1" = -f ] && [ "$2" = "$TIMING_FILE" ] && return 73; return 74; }
python3() {
  [[ "$1" = */install_recovery.py ]] || return 75
  if [ "$VERIFY_STATUS" != 0 ]; then return "$VERIFY_STATUS"; fi
  if [ "$MODE" = --debug ]; then [ "$#" = 9 ] && [ "$9" = --replace-only ]; else [ "$#" = 8 ]; fi
}
""" + exit_trap + verify + '\necho "Installed successfully"\nexit "$FINAL_STATUS"\n'
        for mode, verification, final, expected in [
            ('--verify', 0, 0, 0),
            ('--verify', 42, 0, 42),
            ('--verify', 0, 43, 43),
            ('--debug', 0, 0, 1),
        ]:
            with self.subTest(mode=mode, verification=verification, final=final):
                result = subprocess.run(
                    ['/bin/bash', '-c', code], capture_output=True, text=True, timeout=8,
                    env=dict(os.environ, ROOT_DIR=str(self.root), BUILD_ROOT=str(build), MODE=mode,
                             TIMING_FILE=str(timing), VERIFY_STATUS=str(verification), FINAL_STATUS=str(final),
                             DEST='fixture-dest', PREVIOUS='fixture-previous', REJECTED='fixture-rejected',
                             UPGRADE_PREPARATION='{}', INSTALL_STARTED='0'),
                )
                self.assertEqual(result.returncode, expected, (result.stdout, result.stderr))
                self.assertIn(f'Cleanup failed for timing file: {timing}', result.stderr)
                self.assertEqual('Installed successfully' in result.stdout, verification == 0)
                self.assertEqual(timing.read_text(), 'preserve timing after refusal')

    def test_a3_retained_sizing_completes_even_if_trash_measurement_times_out(self):
        self.isolate_trash()
        output = io.StringIO()

        def fake_process(command, **kwargs):
            process = MagicMock(returncode=0, pid=1234)
            if 'trash_usage' in command[2] and '--apply' not in command:
                process.communicate.side_effect = [subprocess.TimeoutExpired('trash sizing', 1), ('', '')]
            elif 'session_storage' in command[2] and '--apply' not in command:
                row = {'action': 'scratch_size', 'complete': True, 'session_scratch_bytes': 3, 'folders': []}
                process.communicate.return_value = (json.dumps(row), '')
            else:
                process.communicate.return_value = ('', '')
            return contextlib.nullcontext(process)

        with patch.object(clean.subprocess, 'Popen', side_effect=fake_process), \
             patch.object(os, 'killpg'), contextlib.redirect_stdout(output):
            clean.post_install_release(self.root, release=lambda _: 0, sessions_root=self.sessions,
                                       qualification_root=self.qualification, report_timeout=1)

        report = json.loads(output.getvalue())
        self.assertTrue(report['retained_complete'], report)
        self.assertEqual(report['session_scratch_bytes'], 3)
        self.assertEqual(report['trash_coverage']['current_usage'], 'unknown')

    def test_c11_post_install_marks_new_scratch_root_incomplete(self):
        self.isolate_trash()
        existing = self.work('already retained', ['CL-1'])
        waiting = self.work('open ticket', ['CL-2'])
        newly_published = self.sessions / 'spare-Checklist-new' / 'installer' / 'scratchpad' / 'new worker'
        allocations = {existing: 2 * 10**9, waiting: 3 * 10**9, existing.parent: 5 * 10**9,
                       newly_published: 51 * 10**9, newly_published.parent: 51 * 10**9}
        size_observations = []
        output = io.StringIO()

        def sizes(paths):
            newly_published.mkdir(parents=True, exist_ok=True)
            return {path: allocations[path] for path in paths}

        def fixture_process(command, **kwargs):
            if '--apply' in command:
                rows = [{'action': 'preview', 'path': str(existing),
                         'reason': 'running process uses this workspace'}]
            elif 'session_storage' in command[2]:
                observed = clean_scratch.session_storage(self.sessions, 'installer')
                size_observations.append(observed)
                rows = [{'action': 'scratch_size', **observed}]
            else:
                rows = []
            child = MagicMock(returncode=0)
            child.communicate.return_value = ('\n'.join(map(json.dumps, rows)), '')
            return contextlib.nullcontext(child)

        def release(_repo):
            print(json.dumps({'action': 'kept', 'path': str(waiting), 'reason': 'ticket CL-2 is open'}))
            return 0

        with patch.object(clean_scratch, 'background_sizes', return_value=sizes), \
             patch.object(clean, 'release_workspace', return_value=self.root), \
             patch.object(clean.subprocess, 'Popen', side_effect=fixture_process), \
             contextlib.redirect_stdout(output):
            status = clean.post_install_release(self.root, release=release, sessions_root=self.sessions,
                                                qualification_root=self.qualification)

        self.assertTrue(newly_published.is_dir())
        report = json.loads(output.getvalue())
        self.assertFalse(report['retained_complete'], report)
        self.assertIsNone(report['over_budget'])
        self.assertEqual(report['scratch_size']['status'], 'incomplete')
        self.assertIn('changed during size inspection', report['scratch_size']['reason'])
        self.assertEqual({row['path']: row['reason'] for row in report['retained']},
                         {str(existing): 'running process uses this workspace',
                          str(waiting): 'ticket CL-2 is open'})
        observed, = size_observations
        self.assertFalse(observed['complete'], observed)
        self.assertEqual(status, 1)

    def test_a5_reconciliation_reports_observed_staging_identity(self):
        self.isolate_trash()
        source = self.work('staged-fixture', ['CL-1'])
        stamp = clean_scratch.path_stamp(source)
        mover = clean_scratch.ScratchTrash()
        destination = mover.prepare(source, stamp)
        staged = source.with_name(clean_scratch.staging_name(source, 'a' * 32))
        clean_scratch.stage_records_path().parent.mkdir(parents=True)
        clean_scratch.write_stage_records([(source, staged, stamp, destination)], {source: 4096},
                                          run_id='fixture-stopped-between-renames', logical={source: 100})
        mover.rename_exclusive(source, staged)
        receipt, = clean_scratch.reconcile_install_trash('fixture-stopped-between-renames')['unresolved']
        self.assertEqual(receipt.get('staged_path'), str(staged), receipt)
        self.assertEqual(receipt['staged_identity'], clean_scratch.stage_identity(stamp))



class StandaloneTrashReceiptTests(unittest.TestCase):
    setUp = CleanupTests.setUp
    record = CleanupTests.record
    info = CleanupTests.info
    handin = CleanupTests.handin
    move = CleanupTests.move
    move_batch = CleanupTests.move_batch

    def apply_standalone(self, cleaner, route):
        lease = clean.build_lock(self.build, True) if route == 'build' else contextlib.nullcontext()
        with patch.dict(os.environ, CHECKLIST_TRASH_DIR=str(self.trash)), \
             patch.object(clean_scratch.publication, 'publication_path', return_value=self.root / 'publication.lock'), \
             contextlib.redirect_stdout(io.StringIO()) as output, lease:
            (cleaner.builds if route == 'build' else cleaner.evidence)()
        return [json.loads(line) for line in output.getvalue().splitlines()]

    def recovery_candidate(self, route, index=1):
        if route == 'evidence':
            return self.handin(f'CL-{index}')
        candidate = self.build / f'swiftpm-{index:020x}'
        candidate.mkdir()
        return candidate

    def recovery_cleaner(self):
        return clean.Cleaner(self.repo, self.installed, apply=True, process_reader=lambda: [],
                             status_reader=lambda keys: dict.fromkeys(keys, 'done'))

    def test_missing_own_intent_after_staging_refuses_move(self):
        from retire_old_bundles import trash_move_ledger_path

        candidate = self.recovery_candidate('build')
        payload = b'fixture payload' * 8192
        (candidate / 'payload').write_bytes(payload)
        identity = candidate.stat()
        parked = self.root / 'old-ledger'
        stage_original = clean_scratch.TrashReceiptBatch.stage
        injected = []

        def park_ledger(batch, source):
            stage = stage_original(batch, source)
            ledger = trash_move_ledger_path()
            intents, outcomes, issues, _, _ = clean_scratch.read_trash_move_ledger(ledger)
            nonce = batch.intents[source]['id']
            self.assertEqual(Path(intents[nonce]['staged']), stage)
            self.assertEqual((outcomes, issues), ({}, []))
            self.assertTrue(os.path.samestat(stage.stat(), identity))
            ledger.rename(parked)
            injected.append(nonce)
            return stage

        with patch.dict(os.environ, CHECKLIST_TRASH_DIR=str(self.trash)), \
             patch.object(clean_scratch.TrashReceiptBatch, 'stage', park_ledger):
            rows = self.apply_standalone(self.recovery_cleaner(), 'build')
            usage = clean_scratch.trash_usage([self.build])

        old_nonce, = injected
        self.assertIn(old_nonce, parked.read_text())
        decision, = [row for row in rows if row.get('path') == str(candidate)]
        self.assertIn(decision['action'], ('kept', 'kept_error'), rows)
        self.assertTrue(os.path.samestat(candidate.stat(), identity))
        self.assertEqual((candidate / 'payload').read_bytes(), payload)
        self.assertEqual(list(self.trash.iterdir()), [])
        self.assertEqual(usage['trash_coverage']['status'], 'incomplete')
        self.assertIn('ledger replaced during run', usage['trash_coverage']['reasons'])
        self.assertEqual(usage['unledgered_moves'], [])

    def move_then_change_ledger(self, change, parked, identity, injected):
        from retire_old_bundles import trash_move_ledger_path

        move = clean.TrashMover.move

        def replace_after_move(mover, stage, target):
            result = move(mover, stage, target)
            if not os.path.samestat(target.stat(), identity):
                return result
            ledger = trash_move_ledger_path()
            ledger.rename(parked)
            if change == 'replacement':
                ledger.touch()
            elif change == 'copied intents':
                ledger.write_bytes(parked.read_bytes())
            injected.append(target)
            return result

        return replace_after_move

    def test_ledger_replacement_after_rename_preserves_confirmed_move(self):
        cells = [(route, change) for route in ('build', 'evidence')
                 for change in ('missing', 'replacement', 'copied intents')]
        for index, (route, change) in enumerate(cells, 1):
            with self.subTest(route=route, change=change), \
                 patch.dict(os.environ, CHECKLIST_TRASH_DIR=str(self.trash)):
                candidate = self.recovery_candidate(route, index)
                payload = b'confirmed fixture payload' * 8192
                (candidate / 'payload').write_bytes(payload)
                identity = candidate.stat()
                logical = sum(stamp[3] for stamp in clean_scratch.inventory(candidate).values()
                              if not stat.S_ISDIR(stamp[2]))
                parked = self.root / f'old-ledger-{index}'
                injected = []
                replace = self.move_then_change_ledger(change, parked, identity, injected)
                with patch.object(clean.TrashMover, 'move', replace):
                    rows = self.apply_standalone(self.recovery_cleaner(), route)
                destination, = injected
                decision, = [row for row in rows if row.get('path') == str(candidate)]
                self.assertEqual(decision['action'], 'trashed', rows)
                self.assertEqual((decision['trash'], decision['bytes']), (str(destination), logical))
                self.assertFalse(candidate.exists())
                self.assertTrue(os.path.samestat(destination.stat(), identity))
                self.assertEqual((destination / 'payload').read_bytes(), payload)

                usage = clean_scratch.trash_usage([self.build])
                self.assertEqual(usage['trash_coverage']['status'], 'incomplete', usage)
                self.assertIn('ledger replaced during run', usage['trash_coverage']['reasons'])
                self.assertTrue(any(row['source'] == str(candidate) and row['bytes'] == logical
                                    for row in usage['unledgered_moves']), usage)
                self.assertGreater(usage['trash_verified_bytes'], 0, usage)

    def test_bundle_and_slot_report_confirmed_move_after_ledger_replacement(self):
        import retire_old_bundles as bundles

        for route in ('bundle', 'slot'):
            with self.subTest(route=route), patch.dict(os.environ, CHECKLIST_TRASH_DIR=str(self.trash)), \
                 patch.object(bundles, 'executable_paths', return_value=[]), \
                 patch.object(bundles, 'running_paths', return_value=[]), \
                 contextlib.redirect_stdout(io.StringIO()) as output:
                source = (self.apps / '.Checklist-rejected-fixture.app'
                          if route == 'bundle' else self.base / 'slot-1')
                source.mkdir()
                payload = b'fixture data' * 8192
                (source / 'payload').write_bytes(payload)
                identity = source.stat()
                injected = []
                replace = self.move_then_change_ledger('replacement', self.root / ('old-' + route),
                                                      identity, injected)

                with patch.object(clean.TrashMover, 'move', replace):
                    if route == 'bundle':
                        earlier = self.apps / '.Checklist-rejected-earlier.app'
                        earlier.mkdir()
                        (earlier / 'payload').write_bytes(payload)
                        earlier_identity = earlier.stat()
                        receipts = []
                        bundles.retire([earlier, source], receipt=receipts.append)
                        earlier_move, move = receipts
                        self.assertIn(f'moved: {earlier} ->', output.getvalue())
                        self.assertTrue(os.path.samestat(Path(earlier_move['trash']).stat(), earlier_identity))
                        self.assertIn(f'moved: {source} ->', output.getvalue())
                        self.assertEqual(move['bytes'], len(payload))
                    else:
                        entries = clean_scratch.inventory(source)
                        move = slots.trash(source, self.base, entries, verify_source=lambda: None,
                                           verify_tickets=lambda *_: None, verify_staged=lambda *_: None,
                                           process_reader=lambda: [], slot_root=source, slot_entries=entries)
                        self.assertIn('Trash move:', output.getvalue())
                        self.assertEqual(move['bytes'], len(payload))

                destination, = injected
                self.assertEqual(move['trash'], str(destination))
                self.assertFalse(source.exists())
                self.assertTrue(os.path.samestat(destination.stat(), identity))
                self.assertEqual((destination / 'payload').read_bytes(), payload)
                usage = clean_scratch.trash_usage([self.build])
                self.assertEqual(usage['trash_coverage']['status'], 'incomplete', usage)
                self.assertIn('ledger replaced during run', usage['trash_coverage']['reasons'])
                receipt, = [row for row in usage['unledgered_moves'] if row['source'] == str(source)]
                self.assertEqual((receipt['trash'], receipt['bytes']), (str(destination), len(payload)))
                if route == 'bundle':
                    prior, = [row for row in usage['unledgered_moves'] if row['source'] == str(earlier)]
                    self.assertEqual((prior['trash'], prior['bytes']), (earlier_move['trash'], len(payload)))

    def test_verified_retry_settles_older_intent_for_restored_inode(self):
        candidate = self.recovery_candidate('build')
        (candidate / 'payload').write_text('fixture retry work')
        identity = candidate.stat()
        restored = self.build / ('swiftpm-' + '2' * 20)
        with patch.dict(os.environ, CHECKLIST_TRASH_DIR=str(self.trash)):
            with clean_scratch.TrashReceiptBatch('build', [candidate]):
                pass
            first, = self.apply_standalone(self.recovery_cleaner(), 'build')
            self.assertEqual(first['action'], 'trashed', first)
            destination = Path(first['trash'])
            self.assertTrue(os.path.samestat(destination.stat(), identity))
            self.assertEqual(clean_scratch.trash_usage([self.build])['trash_coverage']['status'], 'complete')
            destination.rename(restored)
            self.assertEqual(clean_scratch.trash_usage([self.build])['trash_verified_bytes'], 0)
            second, = self.apply_standalone(self.recovery_cleaner(), 'build')
            self.assertEqual(second['action'], 'trashed', second)
            self.assertTrue(os.path.samestat(Path(second['trash']).stat(), identity))

    def assert_renamed_parent_retains_stage(self, route):
        from retire_old_bundles import trash_move_ledger_path

        candidate = self.recovery_candidate(route)
        old_parent = candidate / 'old-parent'
        source = old_parent / 'interrupted'
        source.mkdir(parents=True)
        (source / 'work').write_text('only copy of retained work')
        with patch.dict(os.environ, CHECKLIST_TRASH_DIR=str(self.trash)), \
             patch.object(clean_scratch.publication, 'publication_path',
                          return_value=self.root / 'publication.lock'):
            with clean_scratch.TrashReceiptBatch('build', [source]) as batch:
                stage = batch.stage(source)
            identity = stage.stat()
            ledger = trash_move_ledger_path()
            intent, = (json.loads(line) for line in ledger.read_bytes().splitlines() if line)
            self.assertEqual(intent['state'], 'intent')
            self.assertEqual(intent['staged'], str(stage))
            self.assertEqual(intent['identity'][:2], [identity.st_dev, identity.st_ino])
            renamed_parent = old_parent.rename(candidate / 'renamed-parent')
            relocated_stage = renamed_parent / stage.name
            self.assertTrue(os.path.samestat(relocated_stage.stat(), identity))

            rows = self.apply_standalone(self.recovery_cleaner(), route)
            usage = clean_scratch.trash_usage([self.build])
            ledger_rows = [json.loads(line) for line in ledger.read_bytes().splitlines() if line]
            self.assertEqual([row for row in ledger_rows if row['id'] == intent['id']], [intent])

        decision, = [row for row in rows if row['path'] == str(candidate)]
        self.assertEqual(usage['trash_coverage']['status'], 'incomplete', usage)
        self.assertTrue(any(str(source) in reason for reason in usage['trash_coverage']['reasons']))
        if decision['action'] == 'trashed':
            moved = Path(decision['trash']) / relocated_stage.relative_to(candidate)
            self.assertTrue(os.path.samestat(moved.stat(), identity))
            self.assertEqual((moved / 'work').read_text(), 'only copy of retained work')
        self.assertIn(decision['action'], ('kept', 'kept_error'), decision)
        self.assertIn('retained for recovery', decision['reason'], decision)
        self.assertTrue(os.path.samestat(relocated_stage.stat(), identity))
        self.assertEqual((relocated_stage / 'work').read_text(), 'only copy of retained work')
        self.assertEqual(list(self.trash.iterdir()), [])

    def test_renamed_parent_does_not_release_recorded_build_stage(self):
        self.assert_renamed_parent_retains_stage('build')

    def test_renamed_parent_does_not_release_recorded_evidence_stage(self):
        self.assert_renamed_parent_retains_stage('evidence')

    def test_recorded_inode_at_an_eligible_candidate_name_still_retains(self):
        for index, route in enumerate(('build', 'evidence'), 1):
            with self.subTest(route=route), \
                 patch.dict(os.environ, CHECKLIST_TRASH_DIR=str(self.trash)), \
                 patch.object(clean_scratch.publication, 'publication_path',
                              return_value=self.root / 'publication.lock'):
                source = self.recovery_candidate(route, index)
                candidate = source.with_name('swiftpm-' + '9' * 20 if route == 'build' else 'CL-9')
                (source / 'work').write_text('interrupted work')
                with clean_scratch.TrashReceiptBatch(route, [source]) as batch:
                    stage = batch.stage(source)
                identity = stage.stat()
                stage.rename(candidate)
                rows = self.apply_standalone(self.recovery_cleaner(), route)
                decision, = [row for row in rows if row['path'] == str(candidate)]
                self.assertIn(decision['action'], ('kept', 'kept_error'), decision)
                self.assertIn('retained for recovery', decision['reason'], decision)
                self.assertTrue(os.path.samestat(candidate.stat(), identity))
                self.assertEqual((candidate / 'work').read_text(), 'interrupted work')
                self.assertEqual(list(self.trash.iterdir()), [])

    def test_stage_names_alone_and_terminal_receipts_allow_retirement(self):
        cells = [(route, case) for route in ('build', 'evidence')
                 for case in ('replacement inode', 'retained outcome', 'moved outcome', 'unstaged intent')]
        for index, (route, case) in enumerate(cells, 1):
            with self.subTest(route=route, case=case), \
                 patch.dict(os.environ, CHECKLIST_TRASH_DIR=str(self.trash)), \
                 patch.object(clean_scratch.publication, 'publication_path',
                              return_value=self.root / 'publication.lock'):
                candidate = self.recovery_candidate(route, index)
                source = candidate / 'ordinary'
                source.mkdir()
                (source / 'payload').write_text('fixture work')
                observed = source
                with clean_scratch.TrashReceiptBatch(route, [source]) as batch:
                    if case != 'unstaged intent':
                        stage = batch.stage(source)
                        observed = stage
                        if case == 'replacement inode':
                            stage.rename(self.root / f'parked-{index}')
                            stage.mkdir()
                            (stage / 'payload').write_text('fixture work')
                        elif case == 'retained outcome':
                            self.assertTrue(batch.restore(source))
                            batch.retain(source)
                            source.rename(stage)
                        elif case == 'moved outcome':
                            destination = self.trash / f'prior-move-{index}'
                            stage.rename(destination)
                            batch.record(source, destination)
                            destination.rename(stage)
                identity = observed.stat()
                rows = self.apply_standalone(self.recovery_cleaner(), route)
                moved, = [row for row in rows if row['path'] == str(candidate)]
                self.assertEqual(moved['action'], 'trashed', moved)
                destination = Path(moved['trash']) / observed.relative_to(candidate)
                self.assertTrue(os.path.samestat(destination.stat(), identity))
                self.assertEqual((destination / 'payload').read_text(), 'fixture work')

    def test_retry_can_stage_the_source_of_an_unstaged_intent(self):
        for index, route in enumerate(('build', 'evidence'), 1):
            with self.subTest(route=route), patch.dict(os.environ, CHECKLIST_TRASH_DIR=str(self.trash)):
                source = self.recovery_candidate(route, index)
                payload = source / 'work'
                payload.write_text('retry work')
                identity = source.stat()
                with clean_scratch.TrashReceiptBatch(route, [source]) as earlier:
                    planned_stage = Path(earlier.intents[source]['staged'])
                self.assertFalse(planned_stage.exists())
                self.assertTrue(os.path.samestat(source.stat(), identity))

                rows = self.apply_standalone(self.recovery_cleaner(), route)
                moved, = [row for row in rows if row['path'] == str(source)]
                self.assertEqual(moved['action'], 'trashed', moved)
                self.assertFalse(source.exists())
                destination = Path(moved['trash'])
                self.assertTrue(os.path.samestat(destination.stat(), identity))
                self.assertEqual((destination / payload.name).read_text(), 'retry work')

    def test_child_candidate_cannot_trim_a_relocated_recorded_container(self):
        for route in ('build', 'evidence'):
            with self.subTest(route=route), patch.dict(os.environ, CHECKLIST_TRASH_DIR=str(self.trash)):
                if route == 'build':
                    container = CleanupTests.capture(self, self.ids[2])
                    child, payload = container / '.build', 'bytes'
                    expected_payload = b'output'
                else:
                    container = self.evidence / 'unscoped'
                    container.mkdir()
                    child = self.handin().rename(container / 'CL-1')
                    payload, expected_payload = 'report', b'evidence'
                child_identity = child.stat()
                source = container.rename(container.with_name('interrupted-container'))
                with clean_scratch.TrashReceiptBatch(route, [source]) as batch:
                    stage = batch.stage(source)
                stage_identity = stage.stat()
                stage.rename(container)

                rows = self.apply_standalone(self.recovery_cleaner(), route)
                decision, = [row for row in rows if row['path'] == str(child)]
                self.assertIn(decision['action'], ('kept', 'kept_error'), decision)
                self.assertIn('retained for recovery', decision['reason'], decision)
                self.assertTrue(os.path.samestat(container.stat(), stage_identity))
                self.assertTrue(os.path.samestat(child.stat(), child_identity))
                self.assertEqual((child / payload).read_bytes(), expected_payload)
                self.assertEqual(list(self.trash.iterdir()), [])

    def sibling_candidates(self, route):
        if route == 'build':
            first, second = (self.build / ('swiftpm-' + '1' * 19 + digit) for digit in '12')
            first.mkdir()
            second.mkdir()
        else:
            first, second = (self.handin(key) for key in ('CL-1', 'CL-2'))
            (second / 'files.json').write_text(json.dumps([{'ticket': 'CL-2'}]))
        for path in (first, second):
            (path / 'payload').write_text(path.name)
        return first, second

    def assert_retained_before_dispatch(self, route, changed):
        first, second = self.sibling_candidates(route)
        statuses = {'CL-1': 'done', 'CL-2': 'done'}
        stage_source = clean.TrashReceiptBatch.stage
        mutations = []

        def stage_sibling(receipt, path):
            if path == second:
                stage, = first.parent.glob('.' + first.name + '-.checklist-trash-*')
                mutations.append(stage.stat().st_ino)
                changed(stage, statuses)
            return stage_source(receipt, path)

        cleaner = clean.Cleaner(self.repo, self.installed, apply=True, process_reader=lambda: [],
                                status_reader=lambda keys: {key: statuses[key] for key in keys})
        with patch.object(clean.TrashReceiptBatch, 'stage', stage_sibling):
            rows = self.apply_standalone(cleaner, route)
        self.assertEqual(mutations, [first.stat().st_ino])
        first_row, = [row for row in rows if row['path'] == str(first)]
        second_row, = [row for row in rows if row['path'] == str(second)]
        self.assertEqual(first_row['action'], 'kept', first_row)
        self.assertEqual(second_row['action'], 'trashed', second_row)
        self.assertGreater(second_row['final_gate_ms'], 0)
        self.assertEqual({Path(second_row['trash'])}, set(self.trash.iterdir()))
        self.assertEqual((first / 'payload').read_text(), first.name)
        return first, first_row, statuses

    def test_build_marker_and_work_arrive_during_sibling_preparation(self):
        # The review injected during an unrelated staged check. That hook is
        # now before dispatch: sibling preparation can still happen then, but
        # sibling checks cannot run between a successful gate and its rename.
        def add_work(stage, _statuses):
            clean_scratch.write_marker(stage, 'fixture-owner', 'hold this build')
            (stage / 'new-work.txt').write_text('work arrived before Trash dispatch')

        first, decision, _ = self.assert_retained_before_dispatch('build', add_work)
        self.assertIn('workspace marker', decision['reason'])
        self.assertEqual((first / 'new-work.txt').read_text(), 'work arrived before Trash dispatch')

    def test_evidence_owner_reopens_during_sibling_preparation(self):
        def reopen(_stage, statuses):
            statuses['CL-1'] = 'active'

        _, decision, statuses = self.assert_retained_before_dispatch('evidence', reopen)
        self.assertIn('CL-1', decision['reason'])
        self.assertEqual(statuses['CL-1'], 'active')

    def test_second_build_gains_open_descendant_before_its_staged_check(self):
        first, second = self.sibling_candidates('build')
        open_files = []
        observations = []
        protected_reason = clean.protected_reason

        def read_processes():
            identities = [os.fstat(fd) for fd in open_files]
            observations.append([(info.st_dev, info.st_ino) for info in identities])
            return clean_scratch.ProcessSnapshot((), observations[-1])

        def check_protection(path, entries, protected, processes, internal_links=False, *, staged=False):
            if staged and path.name.startswith('.' + first.name + '-.checklist-trash-'):
                stage, = self.build.glob('.' + second.name + '-.checklist-trash-*')
                fd = os.open(stage / 'payload', os.O_RDONLY)
                open_files.append(fd)
                self.addCleanup(os.close, fd)
                self.assertTrue(observations and not any(observations))
            return protected_reason(path, entries, protected, processes, internal_links, staged=staged)

        cleaner = clean.Cleaner(self.repo, self.installed, apply=True, process_reader=read_processes)
        with patch.object(clean, 'protected_reason', side_effect=check_protection):
            rows = self.apply_standalone(cleaner, 'build')
        fd, = open_files
        second_row, = [row for row in rows if row['path'] == str(second)]
        self.assertEqual(second_row['action'], 'kept', second_row)
        self.assertIn('running app, CLI or check', second_row['reason'])
        self.assertTrue(os.path.samestat((second / 'payload').stat(), os.fstat(fd)))
        self.assertTrue(any(observations))

    def test_each_final_sample_precedes_its_own_rename(self):
        for route in ('build', 'evidence'):
            with self.subTest(route=route):
                first, second = self.sibling_candidates(route)
                events = []
                protected_reason = clean.protected_reason
                move = clean.TrashMover.move

                def candidate(stage):
                    return next(source.name for source in (first, second)
                                if stage.name.startswith('.' + source.name + '-.checklist-trash-'))

                def protections(path, entries, protected, processes, internal_links=False, *, staged=False):
                    if staged:
                        events.append(('protections', candidate(path)))
                    return protected_reason(path, entries, protected, processes, internal_links, staged=staged)

                def sample():
                    if events and events[-1][0] == 'protections':
                        events.append(('sample', events[-1][1]))
                    return []

                def rename(trash, source, destination):
                    events.append(('move', candidate(source)))
                    return move(trash, source, destination)

                cleaner = clean.Cleaner(self.repo, self.installed, apply=True,
                                        process_reader=sample, status_reader=lambda _: {'CL-1': 'done',
                                                                                         'CL-2': 'done'})
                with patch.object(clean, 'protected_reason', protections), \
                     patch.object(clean.TrashMover, 'move', rename):
                    rows = self.apply_standalone(cleaner, route)
                self.assertEqual(events, [(event, source.name) for source in (first, second)
                                          for event in ('protections', 'sample', 'move')])
                self.assertEqual(len([row for row in rows if row['action'] == 'trashed']), 2)

    def test_capture_retained_when_external_copy_starts_during_final_inventory(self):
        capture = self.build / self.ids[2]
        output = capture / 'products'
        output.mkdir(parents=True)
        (capture / 'capture-manifest.json').write_text(json.dumps({'source_fingerprint': capture.name}))
        (output / 'payload').write_text('work in use by copied app')
        bundle = self.root / 'external-copy/Checklist.app'
        self.info(bundle, capture.name)
        executable = bundle / 'Contents/MacOS/ChecklistApp'
        executable.parent.mkdir()
        executable.write_text('fixture app')
        opened = []
        verify = clean.verify_staged_inventory

        def start_while_comparing(source, staged, before):
            current = verify(source, staged, before)
            if source == output:
                opened.append(executable)
            return current

        cleaner = clean.Cleaner(self.repo, self.installed, apply=True, process_reader=lambda: list(opened))
        with patch.object(clean, 'verify_staged_inventory', start_while_comparing):
            rows = self.apply_standalone(cleaner, 'build')
        self.assertEqual(opened, [executable])
        row, = [row for row in rows if row['path'] == str(output)]
        self.assertEqual(row['action'], 'kept', row)
        self.assertIn('running app bundle uses this capture', row['reason'])
        self.assertTrue((output / 'payload').is_file())
        self.assertFalse(list(self.trash.iterdir()))

    def test_build_and_evidence_final_protections_matrix(self):
        both = {
            'workspace marker': 'workspace marker',
            'recorded stage': 'interrupted Trash move',
            'explicit keep': 'explicitly retained',
            'live store': 'live store retained',
            'qualified copy': 'qualified copy',
            'uncommitted Git work': 'uncommitted Git work',
            'new entry': 'changed',
            'open identity': 'running app, CLI or check',
            'original name': 'stage retained',
        }
        protections = {
            'build': {**both, 'persistent lane': 'persistent SwiftPM lane',
                      'changed installation': 'installation changed'},
            'evidence': {**both, 'reopened ticket': 'open or unknown ticket',
                         'unreadable ticket status': 'fixture status unavailable'},
        }
        stage_source = clean_scratch.TrashReceiptBatch.stage
        installed_info = self.installed / 'Contents/Resources/build-info.json'
        install_contents = installed_info.read_bytes()
        for route, cases in protections.items():
            for index, (protection, expected_reason) in enumerate(cases.items(), 1):
                with self.subTest(route=route, protection=protection):
                    if route == 'build':
                        source = self.build / f'swiftpm-{index:020x}'
                        source.mkdir()
                    else:
                        source = self.handin(f'CL-1-{index}')
                    (source / 'payload').write_text('unique payload')
                    keep = set(self.build.iterdir()) | set(self.evidence.iterdir())
                    keep.remove(source)
                    state = {'status': 'done', 'live': self.live, 'identities': []}
                    observed = []

                    def status(_keys):
                        if state['status'] == 'unreadable':
                            raise ValueError('fixture status unavailable')
                        return {'CL-1': state['status']}

                    cleaner = clean.Cleaner(
                        self.repo, self.installed, apply=True, keep=keep,
                        process_reader=lambda: clean_scratch.ProcessSnapshot((), state['identities']),
                        status_reader=status)

                    def stage_candidate(ledger, path):
                        stage = stage_source(ledger, path)
                        if path != source:
                            return stage
                        observed.append(stage)
                        if protection == 'workspace marker':
                            clean_scratch.write_marker(stage, 'fixture-owner', 'keep build work')
                        elif protection == 'recorded stage':
                            child = stage / 'pending-work'
                            child.mkdir()
                            with clean_scratch.TrashReceiptBatch('evidence', [child]) as ledger:
                                ledger.stage(child)
                        elif protection == 'explicit keep':
                            cleaner.keep.append(path)
                        elif protection == 'live store':
                            state['live'] = stage
                        elif protection == 'qualified copy':
                            clean_scratch.write_marker(stage, 'fixture-owner', 'qualified',
                                                       source_fingerprint=self.ids[0])
                            clean_scratch.write_marker(stage, 'fixture-owner', release=True)
                        elif protection == 'uncommitted Git work':
                            subprocess.run(['git', 'init', '-q', str(stage)], check=True, capture_output=True)
                        elif protection == 'new entry':
                            (stage / 'new file').write_text('late change')
                        elif protection == 'open identity':
                            opened = (stage / 'payload').stat()
                            state['identities'].append((opened.st_dev, opened.st_ino))
                        elif protection == 'original name':
                            path.mkdir()
                            (path / 'work').write_text('different workspace')
                        elif protection == 'persistent lane':
                            (self.build / f'lane-{index:020x}' / 'source').mkdir(parents=True)
                        elif protection == 'changed installation':
                            installed_info.write_text(json.dumps({'source_fingerprint': self.ids[2]}))
                        elif protection == 'reopened ticket':
                            state['status'] = 'active'
                        elif protection == 'unreadable ticket status':
                            state['status'] = 'unreadable'
                        return stage

                    try:
                        with patch.object(clean_scratch.TrashReceiptBatch, 'stage', stage_candidate), \
                             patch.object(clean.slots, 'live_root', side_effect=lambda: state['live']):
                            rows = self.apply_standalone(cleaner, route)
                    finally:
                        if protection == 'changed installation':
                            installed_info.write_bytes(install_contents)
                    staged, = observed
                    retained, = [row for row in rows if row['path'] == str(source)]
                    self.assertIn(retained['action'], ('kept', 'kept_error'), retained)
                    self.assertIn(expected_reason, retained['reason'], retained)
                    target = staged if staged.exists() else source
                    self.assertEqual((target / 'payload').read_text(), 'unique payload')
                    self.assertFalse(list(self.trash.iterdir()), rows)

    def test_intent_write_does_not_authorize_build_or_evidence_replacements(self):
        import retire_old_bundles as bundles

        append = bundles.append_trash_move_ledger
        cells = [(route, change) for route in ('build', 'evidence')
                 for change in ('replace', 'entries', 'process', 'route_policy')]
        for index, (route, change) in enumerate(cells, 1):
            with self.subTest(route=route, change=change):
                if route == 'build':
                    source = self.build / f'swiftpm-{index:020x}'
                    source.mkdir()
                    lock = clean.build_lock(self.build, True)
                else:
                    source = self.handin(f'CL-1-exact-layout-{index}')
                    lock = contextlib.nullcontext()
                (source / 'obsolete').write_text('rebuildable')
                parked = self.root / f'original-{index}'
                protected = self.root / f'replacement-{index}'
                protected.mkdir()
                clean_scratch.write_marker(protected, 'fixture-owner', 'preserve this workspace')
                (protected / 'work.txt').write_text('unique protected work')
                replacement_inode = protected.stat().st_ino
                processes = []
                statuses = {'CL-1': 'done'}
                injections = []

                def publish_intent(rows):
                    rows = list(rows)
                    append(rows)
                    if not any(row['state'] == 'intent' and row['source'] == str(source) for row in rows):
                        return
                    injections.append(change)
                    if change == 'replace':
                        source.rename(parked)
                        protected.rename(source)
                    elif change == 'entries':
                        (source / 'new work').write_text('unique')
                    elif change == 'process':
                        processes.append(source / 'obsolete')
                    elif route == 'build':
                        (self.build / f'lane-{index:020x}' / 'source').mkdir(parents=True)
                    else:
                        statuses['CL-1'] = 'active'

                cleaner = clean.Cleaner(self.repo, self.installed, apply=True,
                                        process_reader=lambda: list(processes),
                                        status_reader=lambda keys: dict(statuses),
                                        keep=tuple(self.build.iterdir()) + tuple(self.evidence.iterdir()))
                cleaner.keep.remove(source)
                with patch.dict(os.environ, CHECKLIST_TRASH_DIR=str(self.trash)), \
                     patch.object(bundles, 'append_trash_move_ledger', side_effect=publish_intent), \
                     contextlib.redirect_stdout(io.StringIO()) as output, lock:
                    (cleaner.builds if route == 'build' else cleaner.evidence)()
                rows = [json.loads(line) for line in output.getvalue().splitlines()]
                self.assertEqual(injections, [change], rows)
                decision, = [row for row in rows if row['path'] == str(source)]
                self.assertIn(decision['action'], ('kept', 'kept_error'), decision)
                self.assertFalse(list(self.trash.iterdir()), rows)
                if change == 'replace':
                    self.assertEqual(source.stat().st_ino, replacement_inode)
                    self.assertEqual((source / 'work.txt').read_text(), 'unique protected work')
                    self.assertTrue((parked / 'obsolete').is_file())
                else:
                    self.assertTrue((source / 'obsolete').is_file())

    def test_staged_build_use_and_reopened_evidence_are_retained(self):
        from retire_old_bundles import is_trash_stage

        build = self.build / ('swiftpm-' + '2' * 20)
        build.mkdir()
        (build / 'open').write_text('payload')
        handin = self.handin()
        statuses = {'CL-1': 'done'}
        prepare = clean.TrashMover.prepare

        def prepare_destination(trash, source, stamp):
            if source == handin:
                statuses['CL-1'] = 'active'
            return prepare(trash, source, stamp)

        def observe():
            for path in self.build.iterdir():
                if is_trash_stage(path):
                    info = (path / 'open').stat()
                    return clean_scratch.ProcessSnapshot((), [(info.st_dev, info.st_ino)])
            return []

        cleaner = clean.Cleaner(self.repo, self.installed, apply=True, process_reader=observe,
                                status_reader=lambda keys: dict(statuses))
        with patch.dict(os.environ, CHECKLIST_TRASH_DIR=str(self.trash)), \
             patch.object(clean_scratch.publication, 'publication_path', return_value=self.root / 'publication.lock'), \
             patch.object(clean.TrashMover, 'prepare', prepare_destination), \
             contextlib.redirect_stdout(io.StringIO()) as output:
            with clean.build_lock(self.build, True):
                cleaner.builds()
            cleaner.evidence()
            usage = clean_scratch.trash_usage()
        rows = [json.loads(line) for line in output.getvalue().splitlines()]
        reasons = {row['path']: row['reason'] for row in rows if row['action'] == 'kept'}
        self.assertIn('running app, CLI or check', reasons[str(build)])
        self.assertIn('CL-1', reasons[str(handin)])
        self.assertEqual(statuses['CL-1'], 'active')
        self.assertTrue((build / 'open').is_file())
        self.assertTrue((handin / 'report').is_file())
        self.assertFalse(list(self.trash.iterdir()))
        self.assertEqual(usage['trash_coverage']['status'], 'complete', usage)

    def test_unverified_native_destination_never_counts_original_size(self):
        source = self.handin()
        source.chmod(0o555)
        wrong = self.root / 'unrelated'
        wrong.mkdir()
        (wrong / 'work').write_text('unique')
        destination = self.trash / 'unrelated'

        def incorrect_result(stage, planned_destination):
            self.assertTrue((stage / 'report').is_file())
            self.assertEqual(planned_destination.parent, self.trash)
            wrong.rename(destination)
            return destination

        cleaner = clean.Cleaner(self.repo, self.installed, apply=True, process_reader=lambda: [],
                                status_reader=lambda keys: {'CL-1': 'done'})
        with patch.dict(os.environ, CHECKLIST_TRASH_DIR=str(self.trash)), \
             patch.object(clean_scratch.publication, 'publication_path', return_value=self.root / 'publication.lock'), \
             patch.object(clean.TrashMover, 'move', side_effect=incorrect_result), \
             contextlib.redirect_stdout(io.StringIO()) as output:
            cleaner.evidence()
            usage = clean_scratch.trash_usage()
        row = json.loads(output.getvalue())
        self.assertEqual(row['action'], 'trash_unverified', row)
        self.assertEqual(row['trash'], str(destination), row)
        self.assertIsNone(row['bytes'], row)
        self.assertEqual(cleaner.moved, 0)
        self.assertEqual(usage['trash_coverage']['status'], 'incomplete', usage)
        self.assertEqual(usage['trash_verified_bytes'], 0, usage)
        self.assertIn(str(destination), '\n'.join(usage['trash_coverage']['reasons']))
        self.assertTrue((source / 'report').is_file())
        self.assertEqual(stat.S_IMODE(source.stat().st_mode), 0o555)
        source.chmod(0o755)

    def test_scratch_holds_only_a_matching_interrupted_standalone_stage(self):
        workspace = self.root / 'worker'
        workspace.mkdir()
        source = workspace / 'hand-in'
        source.mkdir()
        lookalike = workspace / ('.hand-in-.checklist-trash-' + 'c' * 32)
        lookalike.mkdir()
        with patch.dict(os.environ, CHECKLIST_TRASH_DIR=str(self.trash)):
            self.assertIsNone(clean_scratch.workspace_protection(
                workspace, clean_scratch.inventory(workspace), scratch=True))
            with clean_scratch.TrashReceiptBatch('evidence', [source]) as ledger:
                staged = ledger.stage(source)
            reason = clean_scratch.workspace_protection(
                workspace, clean_scratch.inventory(workspace), scratch=True)
        self.assertIn(str(staged), reason)
        self.assertIn('interrupted Trash move retained', reason)

    def assert_report_tracks_trash_move(self, source, cleanup):
        (source / 'payload').write_bytes(b'current allocated bytes' * 12000)
        cleaner = clean.Cleaner(self.repo, self.installed, apply=True,
                                process_reader=lambda: [], status_reader=lambda keys: {'CL-1': 'done'})
        with patch.dict(os.environ, CHECKLIST_TRASH_DIR=str(self.trash)), \
             patch.object(clean_scratch.publication, 'publication_path',
                          return_value=self.root / 'publication.lock'), \
             contextlib.redirect_stdout(io.StringIO()) as output:
            cleanup(cleaner)
            rows = [json.loads(line) for line in output.getvalue().splitlines()]
            move, = [row for row in rows if row['action'] == 'trashed']
            self.assertGreater(move['final_gate_ms'], 0)
            self.assertFalse(cleaner.failed, rows)
            self.assertFalse(source.exists())
            destination = Path(move['trash'])
            self.assertEqual(destination.parent, self.trash)
            usage_line = subprocess.check_output(['/usr/bin/du', '-sk', str(destination)])
            size = int(usage_line.split(b'\t', 1)[0]) * 1024
            self.assertGreater(size, 0)
            usage = clean_scratch.storage_report({'build': [self.build]}, 10**9)
            self.assertEqual(usage['trash_bytes'], size, usage)
            self.assertEqual(usage['trash_coverage']['status'], 'complete')
            destination.rename(self.root / 'restored')
            usage = clean_scratch.storage_report({'build': [self.build]}, 10**9)
            self.assertEqual(usage['trash_bytes'], 0, usage)

    def test_standalone_build_move_counts_until_it_leaves_trash(self):
        legacy = self.build / ('swiftpm-' + '1' * 20)
        legacy.mkdir()
        self.assert_report_tracks_trash_move(legacy, lambda cleaner: cleaner.builds())

    def test_clean_swiftpm_dependency_checkout_can_retire(self):
        legacy = self.build / ('swiftpm-' + '1' * 20)
        checkout = legacy / 'checkouts/dependency'
        checkout.mkdir(parents=True)
        git = ['git', '-C', str(checkout), '-c', 'user.name=Fixture',
               '-c', 'user.email=fixture@example.invalid', '-c', 'commit.gpgsign=false',
               '-c', 'core.hooksPath=/dev/null']
        subprocess.run([*git, 'init', '-q'], check=True, capture_output=True)
        (checkout / 'tracked.txt').write_text('clean dependency')
        subprocess.run([*git, 'add', 'tracked.txt'], check=True, capture_output=True)
        subprocess.run([*git, 'commit', '-qm', 'fixture'], check=True, capture_output=True)

        cleaner = clean.Cleaner(self.repo, self.installed, apply=True, process_reader=lambda: [])
        rows = self.apply_standalone(cleaner, 'build')
        row, = [row for row in rows if row['path'] == str(legacy)]
        self.assertEqual(row['action'], 'trashed', row)
        self.assertGreater(row['final_gate_ms'], 0)
        self.assertEqual((Path(row['trash']) / 'checkouts/dependency/tracked.txt').read_text(),
                         'clean dependency')

    def test_evidence_move_counts_until_it_leaves_trash(self):
        self.assert_report_tracks_trash_move(self.handin('CL-1\nevidence'), lambda cleaner: cleaner.evidence())

    def test_interrupted_receipt_keeps_coverage_incomplete(self):
        source = self.handin()
        destination = self.trash / 'handoff-interrupted'
        with patch.dict(os.environ, CHECKLIST_TRASH_DIR=str(self.trash)), \
             patch.object(clean_scratch.publication, 'publication_path',
                          return_value=self.root / 'publication.lock'):
            with clean_scratch.TrashReceiptBatch('evidence', [source]):
                source.rename(destination)
            usage = clean_scratch.trash_usage()
        self.assertIsNone(usage['trash_bytes'], usage)
        self.assertEqual(usage['trash_coverage']['status'], 'incomplete')
        self.assertIn('Trash move intent has no verified outcome: ' + str(source),
                      usage['trash_coverage']['reasons'])
        self.assertTrue((destination / 'report').is_file())


class TmpdirIsolationTests(unittest.TestCase):
    def test_cleanup_with_tmpdir_in_another_marked_scratch_session(self):
        with tempfile.TemporaryDirectory(dir='/private/tmp') as directory:
            scratch = Path(directory) / 'other-session/scratchpad/workspace'
            scratch.mkdir(parents=True)
            clean_scratch.write_marker(scratch, 'other-session', 'fake caller scratch')
            identities = ('CODEX_THREAD_ID', 'CLAUDE_SESSION_ID', 'CHECKLIST_SESSION_ID',
                          'CLAUDE_CODE_SESSION_ID')
            for identity in (None,) + identities:
                with self.subTest(identity=identity):
                    environment = dict.fromkeys(identities, '')
                    if identity:
                        environment[identity] = 'other-session'
                    environment['TMPDIR'] = str(scratch)
                    with patch.dict(os.environ, environment), \
                         patch.object(tempfile, 'tempdir', str(scratch)):
                        # Construct a fresh fixture under the hostile caller environment.
                        # Its real cleanup path must still move only obsolete outputs.
                        result = unittest.TestResult()
                        CleanupTests('test_preview_changes_nothing_and_apply_preserves_both_builds_and_all_receipts').run(result)
                        self.assertEqual(result.testsRun, 1)
                        self.assertTrue(result.wasSuccessful(), result.errors + result.failures)
            # Isolation must not weaken real scratch ownership or ancestor protection.
            child = scratch / 'foreign-workspace'; child.mkdir()
            with self.assertRaisesRegex(ValueError, 'another scratch session'):
                clean_scratch.write_marker(child, 'fixture-session', 'foreign fixture')
            self.assertIn('persistent workspace marker',
                          clean_scratch.workspace_protection(child, clean_scratch.inventory(child)))



class ReleaseWorkspaceTests(unittest.TestCase):
    """CL-359: an install built from an integration copy reads ticket statuses in the registered checkout."""
    def test_environment_then_local_origin_then_repo(self):
        with tempfile.TemporaryDirectory() as tmp:
            checkout, copy, plain = Path(tmp) / 'checkout', Path(tmp) / 'copy', Path(tmp) / 'plain'
            for folder in (checkout, plain):
                subprocess.run(['git', 'init', '-q', str(folder)], check=True)
            subprocess.run(['git', 'clone', '-q', str(checkout), str(copy)], check=True, capture_output=True)
            self.assertEqual(clean.release_workspace(copy, {'CHECKLIST_WORKSPACE': str(plain)}), plain.resolve())
            self.assertEqual(clean.release_workspace(copy, {}), checkout.resolve())
            self.assertEqual(clean.release_workspace(plain, {}), plain.resolve())

    def test_archive_uses_the_invoking_checkout_if_available(self):
        with tempfile.TemporaryDirectory() as tmp:
            checkout, archive = Path(tmp) / 'checkout', Path(tmp) / 'archive'
            (checkout / '.git').mkdir(parents=True)
            (checkout / 'script').mkdir()
            (checkout / 'script/clean_scratch.py').touch()
            archive.mkdir()
            with patch.object(Path, 'cwd', return_value=checkout.resolve()):
                self.assertEqual(clean.release_workspace(archive, {}), checkout.resolve())
            with patch.object(Path, 'cwd', return_value=archive.resolve()):
                self.assertEqual(clean.release_workspace(archive, {}), archive.resolve())

if __name__ == '__main__': unittest.main()
