"""Scratch retirement regressions using temporary workspaces and Trash."""
import errno
import io
import json
from contextlib import ExitStack, redirect_stdout
import os
from pathlib import Path
import sys
import subprocess
import time
import unittest
from unittest.mock import patch
sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'script'))
sys.path.insert(0, str(Path(__file__).resolve().parent))
import clean_scratch as cleanup
import test_clean_scratch as scratch_fixtures
from test_clean_scratch import CleanScratchTests, capture_pair

class ReleasedFolderTests(unittest.TestCase):
    setUp = CleanScratchTests.setUp
    item = CleanScratchTests.item
    write = CleanScratchTests.write
    plan = CleanScratchTests.plan
    run_cleanup = CleanScratchTests.run_cleanup

    def released(self, name='released'):
        root = self.item(name)
        cleanup.write_marker(root, 'session', 'retired workspace')
        cleanup.write_marker(root, 'session', release=True)
        return root

    def test_manual_release_moves_whole_root_once_including_managed_and_git(self):
        root = self.released()
        for n in range(600):
            self.write(root, f'store-copy/managed/{n}', b'copied managed file')
        self.write(root, 'src/.git/config', b'private git metadata')
        self.write(root, 'notes.md', b'evidence preserved externally before release')
        moved = []
        def rename(paths, *, staged):
            for path in paths:
                moved.append(path)
                destination = self.trash / path.name
                staged.rename(destination)
                yield path, destination
        with patch.object(cleanup, 'du_sizes', side_effect=AssertionError('per-move size scan')):
            result, records = self.run_cleanup(apply=True, mover=rename)
        self.assertEqual(result, 0)
        self.assertEqual(moved, [root])
        self.assertEqual(len([r for r in records if r['action'] == 'trash_move']), 1)
        self.assertTrue((self.trash/root.name/'store-copy/managed/599').is_file())

    def test_release_keeps_prior_quiet_time_and_other_recent_changes_still_hold(self):
        root = self.item('quiet')
        file = self.write(root, 'store-copy/managed/object', b'old content')
        cleanup.write_marker(root, 'session', 'retired workspace', tickets=['CL-367'])
        before = cleanup.inventory(root)
        latest = max(max(e[4], e[5]) / 1e9 for e in before.values())
        cleanup.write_marker(root, 'session', release=True)
        after = (root / cleanup.WORKSPACE_MARKER).stat().st_ctime_ns / 1e9
        now = (latest + after) / 2 + cleanup.QUIET_SECONDS
        self.assertEqual(self.plan(root, now=now)['moves'], [root])
        os.utime(file, (latest+300, latest+300))
        self.assertEqual(self.plan(root, now=now)['moves'], [])
        other = self.item('new-directory-entry')
        cleanup.write_marker(other, 'session', 'release proof')
        cleanup.write_marker(other, 'session', release=True)
        self.write(other, 'new-name')
        self.assertIn('last 45 minutes', self.plan(other, now=time.time())['reason'])

    def test_manual_release_still_holds_nested_marker_process_keep_and_installed_copy(self):
        root = self.released()
        self.write(root, 'store-copy/data', b'copy')
        nested = root/'inner'; nested.mkdir()
        cleanup.write_marker(nested, 'session', 'still assigned', tickets=['CL-367'])
        self.assertIn('persistent workspace', self.plan(root)['reason'])
        cleanup.write_marker(nested, 'session', release=True)
        for kwargs in [{'processes':[root/'store-copy/data']}, {'keep':[root]}, {'fingerprint':None}]:
            self.assertEqual(self.plan(root, **kwargs)['moves'], [])
        self.write(root, 'build-info.json', json.dumps({'source_fingerprint':self.fingerprint}).encode())
        self.assertEqual(self.plan(root)['moves'], [])

    def test_shared_size_row_rechecks_marker_change_instead_of_printing_null(self):
        root = self.item('held-then-released')
        self.write(root, 'managed/object', b'content')
        cleanup.write_marker(root, 'session', 'assigned', tickets=['CL-367'])
        original = cleanup.held_preview
        calls = []
        def release_after_probe(*args, **kwargs):
            result = original(*args, **kwargs)
            calls.append(result)
            if len(calls) == 1:
                cleanup.write_marker(root, 'session', release=True)
            return result
        output = io.StringIO()
        with patch.object(cleanup, 'held_preview', side_effect=release_after_probe), redirect_stdout(output):
            failed = cleanup.preview_items([(root, 'session')], self.objects, set(), self.fingerprint,
                [], lambda: self.now, 'session', False, sizer=lambda paths: {p: 4096 for p in paths})
        self.assertFalse(failed)
        row = json.loads(output.getvalue())
        self.assertIsInstance(row, dict)
        self.assertEqual(row['eligible_paths'], [str(root)])

    def test_many_large_released_trees_use_one_rename_each(self):
        roots=[]
        counts=[41162, 8192, 8192]
        for number in range(3):
            root=self.released(f'released-{number}'); roots.append(root)
            managed=root/'store-copy/managed'; managed.mkdir(parents=True)
            for n in range(counts[number]): (managed/str(n)).write_bytes(b'managed')
            # Logical size exercises byte accounting; sparse bytes are not 96 GiB on disk.
            with (root/'store-copy/large').open('wb') as output: output.truncate(32*1024**3)
        moves=[]
        def rename(paths, *, staged):
            for path in paths:
                moves.append(path); destination=self.trash/path.name
                staged.rename(destination); yield path,destination
        load=subprocess.check_output(['sysctl','-n','vm.loadavg'],text=True).strip()
        started=time.monotonic()
        with patch.object(cleanup,'du_sizes',side_effect=AssertionError('repeated sizing')):
            result,records=self.run_cleanup(apply=True,mover=rename)
        elapsed=time.monotonic()-started
        print(json.dumps({'case':'released managed trees', 'file_counts':counts,
                          'apply_wall_seconds':elapsed,'load':load,'root_renames':len(moves)}),flush=True)
        self.assertLess(elapsed,300,'multi-folder apply exceeded five minutes')
        self.assertEqual(result,0)
        self.assertEqual(moves,roots)
        self.assertEqual(sum(r['bytes'] for r in records if r['action']=='trash_move'),
                         3*32*1024**3 + sum(counts)*7 + sum((self.trash/r.name/cleanup.WORKSPACE_MARKER).stat().st_size for r in roots))


class DebugTreePolicyTests(unittest.TestCase):
    setUp = CleanScratchTests.setUp
    item = CleanScratchTests.item
    write = CleanScratchTests.write
    plan = CleanScratchTests.plan
    run_cleanup = CleanScratchTests.run_cleanup
    cli = CleanScratchTests.cli

    def register(self, root, *flags):
        arguments = self.cli() + ['--mark', str(root), '--purpose', 'Swift workspace', '--ticket', 'CL-537', *flags]
        output = io.StringIO()
        with patch.object(sys, 'argv', arguments), redirect_stdout(output):
            code = cleanup.main()
        return code, json.loads(output.getvalue())

    def test_registration_enforces_one_debug_tree_and_keeps_a_reused_worker_held(self):
        root = self.item('worker')
        code, initial = self.register(root)
        self.assertEqual(code, 0)
        cleanup.write_marker(root, 'session', release=True)
        primary = self.write(root, '.build/output.o', b'primary debug tree')
        duplicate = self.write(root, 'src/.build/output.o', b'legacy duplicate')

        code, row = self.register(root)
        self.assertEqual(code, 1, 'a worker with two independent debug trees is not configured for reuse')
        self.assertEqual(initial.get('debug_scratch_path'), str(root / '.build'))
        self.assertIn(str(duplicate.parent), row['debug_tree_issue'])
        self.assertFalse(cleanup.read_marker(root)['released'])
        result, rows = self.run_cleanup()
        self.assertEqual(result, 0)
        self.assertEqual(rows[0]['eligible_paths'], [])
        self.assertIn(str(duplicate.parent), rows[0]['debug_tree_issue'])
        result, _ = self.run_cleanup(apply=True)
        self.assertEqual(result, 0)
        self.assertEqual(primary.read_bytes(), b'primary debug tree')
        self.assertEqual(duplicate.read_bytes(), b'legacy duplicate')

    def test_released_stage_keeps_primary_tree_and_lane_while_pruning_plain_duplicate(self):
        root = self.item('stage')
        cleanup.write_marker(root, 'session', 'stage workspace', tickets=['CL-537'], stage=True,
                             ticket_binding=scratch_fixtures.fixture_ticket_binding(['CL-537']))
        lane = self.write(root, 'src/.local/build/capture/artifact', b'stage release lane')
        primary = self.write(root, '.build/output.o', b'primary debug tree')
        duplicate = self.write(root, 'src/.build/output.o', b'duplicate debug tree')
        cleanup.write_marker(root, 'session', release=True)

        decision = self.plan(root)
        self.assertEqual(decision['moves'], [duplicate.parent])
        self.assertEqual(self.plan(root, processes=[duplicate])['moves'], [])
        result, rows = self.run_cleanup(apply=True,
                                        ticket_status_reader=scratch_fixtures.fixture_ticket_status({'CL-537': 'done'}))
        self.assertEqual(result, 0)
        receipts = [row for row in rows if row['action'] == 'trash_move']
        self.assertEqual([row['source'] for row in receipts], [str(duplicate.parent)])
        self.assertEqual(lane.read_bytes(), b'stage release lane')
        self.assertEqual(primary.read_bytes(), b'primary debug tree')
        self.assertFalse(duplicate.parent.exists())


class RegisteredStageDebugTreeTests(unittest.TestCase):
    setUp = CleanScratchTests.setUp
    item = CleanScratchTests.item
    write = CleanScratchTests.write
    plan = CleanScratchTests.plan
    run_cleanup = CleanScratchTests.run_cleanup
    cli = CleanScratchTests.cli

    def staged_worker(self):
        root = self.item('released-real-stage')
        capture = root / 'src/.local/build' / self.fingerprint
        manifest = {'source_fingerprint': self.fingerprint, 'source_root': str(root / 'src')}
        self.write(capture, 'capture-manifest.json', json.dumps(manifest).encode())
        cleanup.write_owner_record(capture, ['CL-537'], 'build', 'qualified release stage')
        self.write(capture, 'build-verification.json', json.dumps({
            'captured_source_verified': True, 'source_fingerprint': self.fingerprint,
        }).encode())
        self.write(capture, 'source/Package.swift', self.package)
        self.write(capture, 'Checklist.app/Contents/MacOS/ChecklistApp')
        self.write(capture, 'Checklist.app/Contents/Resources/build-info.json',
                   json.dumps({'source_fingerprint': self.fingerprint}).encode())
        self.write(root, '.build/debug/products.o')
        self.write(root, 'src/.build/debug/duplicate.o')
        (root / '.build/products').symlink_to('debug')
        cleanup.write_marker(root, 'session', 'release stage', tickets=['CL-537'], stage=True,
                             ticket_binding=scratch_fixtures.fixture_ticket_binding(['CL-537']))
        cleanup.write_marker(root, 'session', release=True)
        return root, capture

    def test_released_registered_stage_retires_only_the_independent_duplicate(self):
        root, capture = self.staged_worker()
        duplicate = root / 'src/.build'
        stage_before = cleanup.inventory(capture)
        primary_before = cleanup.inventory(root / '.build')

        code, rows = self.run_cleanup()
        self.assertEqual(code, 0)
        self.assertEqual(rows[0]['eligible_paths'], [str(duplicate)])
        code, rows = self.run_cleanup(apply=True,
                                      ticket_status_reader=scratch_fixtures.fixture_ticket_status({'CL-537': 'done'}))
        self.assertEqual(code, 0, rows)
        self.assertEqual([row['source'] for row in rows if row['action'] == 'trash_move'], [str(duplicate)])
        self.assertFalse(duplicate.exists())
        self.assertEqual(cleanup.inventory(capture), stage_before)
        self.assertEqual(cleanup.inventory(root / '.build'), primary_before)

    def test_registered_stage_keeps_duplicate_if_retained_data_uses_it(self):
        root, capture = self.staged_worker()
        dependency = capture / 'requires-debug-output'
        dependency.symlink_to(root / 'src/.build/debug/duplicate.o')
        code, rows = self.run_cleanup(apply=True)
        self.assertEqual(code, 0)
        self.assertFalse(any(row['action'] == 'trash_move' for row in rows))
        self.assertTrue(dependency.is_file())

    def test_registered_stage_keeps_duplicate_that_has_qualified_evidence(self):
        root, _ = self.staged_worker()
        qualified = self.write(root, 'src/.build/debug/build-info.json',
                               json.dumps({'source_fingerprint': self.fingerprint}).encode())
        code, rows = self.run_cleanup(apply=True)
        self.assertEqual(code, 0)
        self.assertFalse(any(row['action'] == 'trash_move' for row in rows))
        self.assertTrue(qualified.is_file())

    def test_registered_stage_restores_duplicate_if_a_new_dependency_appears(self):
        root, capture = self.staged_worker()
        dependency = capture / 'requires-debug-output'
        payload = root / 'src/.build/debug/duplicate.o'
        stage = cleanup.ScratchTrash.stage

        def publish_dependency(trash, source):
            staged = stage(trash, source)
            dependency.symlink_to(payload)
            return staged

        with patch.object(cleanup.ScratchTrash, 'stage', new=publish_dependency):
            code, rows = self.run_cleanup(apply=True)
        self.assertEqual(code, 1)
        self.assertFalse(any(row['action'] == 'trash_move' for row in rows))
        self.assertTrue(payload.is_file())
        self.assertTrue(dependency.is_file())

    def test_managed_debug_path_checks_the_layout_immediately_before_build(self):
        root = self.item('managed-worker')
        cleanup.write_marker(root, 'session', 'debug workspace', tickets=['CL-537'])
        argv = self.cli() + ['--worker-debug-path', str(root)]
        output = io.StringIO()
        with patch.object(sys, 'argv', argv), redirect_stdout(output):
            self.assertEqual(cleanup.main(), 0)
        self.assertEqual(output.getvalue().strip(), str(root / '.build'))

        duplicate = self.write(root, 'src/.build/debug/duplicate.o')
        output = io.StringIO()
        with patch.object(sys, 'argv', argv), redirect_stdout(output):
            with self.assertRaisesRegex(ValueError, 'noncanonical SwiftPM debug path'):
                cleanup.main()
        self.assertEqual(output.getvalue(), '')
        self.assertFalse(cleanup.read_marker(root)['released'])
        self.assertTrue(duplicate.is_file())


class InstallReleaseAuthorityTests(unittest.TestCase):
    setUp = CleanScratchTests.setUp
    item = CleanScratchTests.item
    write = CleanScratchTests.write
    run_cleanup = CleanScratchTests.run_cleanup
    cli = CleanScratchTests.cli

    project = '00000000-0000-0000-0000-000000000101'
    other_project = '00000000-0000-0000-0000-000000000102'
    ticket_id = '00000000-0000-0000-0000-000000000103'
    other_ticket = '00000000-0000-0000-0000-000000000104'

    def mark_bound(self, root, project, ticket_id, released=False):
        # Write a starter marker with explicit immutable IDs. The P537 reader
        # tolerates these fields but ignores them when deciding release.
        marker = {'version': 1, 'session_id': 'session', 'purpose': 'fixture workspace',
                  'tickets': ['CL-1'], 'released': released,
                  'workspace_identity': cleanup.workspace_identity(root),
                  'ticket_binding': {'project_id': project, 'tickets': {'CL-1': ticket_id}}}
        if released:
            marker.update(release_origin='ticket', released_for_tickets=['CL-1'])
        (root / cleanup.WORKSPACE_MARKER).write_text(json.dumps(marker))

    def cli_release(self, category, response_ticket=None):
        observations = []
        response_ticket = response_ticket or self.ticket_id
        fake_cli = self.root / 'fake-cli'
        source = (
            '#!' + sys.executable + '\n'
            'import json, sys\n'
            'method, args = sys.argv[2], json.loads(sys.argv[3])\n'
            f'with open({str(self.root / "calls.jsonl")!r}, "a") as out:\n'
            '    out.write(json.dumps([method, args]) + "\\n")\n'
            'if method == "project_resolve":\n'
            f'    data = {{"projects": [{{"id": {self.project!r}}}]}}\n'
            'else:\n'
            f'    data = {{"key": "CL-1", "id": {response_ticket!r}, '
            f'"project_id": {self.project!r}, "status_category": {category!r}}}\n'
            'print(json.dumps({"data": data}))\n'
        )
        fake_cli.write_text(source)
        fake_cli.chmod(0o700)
        with patch.object(sys, 'argv', self.cli() + ['--release-done', '--cli', str(fake_cli)]), \
             redirect_stdout(io.StringIO()) as output:
            status = cleanup.main()
        log = self.root / 'calls.jsonl'
        if log.exists():
            observations = list(map(json.loads, log.read_text().splitlines()))
        return status, list(map(json.loads, output.getvalue().splitlines())), observations

    def test_install_apply_retains_idle_unmarked_sibling_absent_from_release_pass(self):
        worker = self.item('unmarked-sibling')
        work = self.write(worker, 'hand-in', b'work the install did not release')
        self.now = time.time() + 8 * 86400
        status, rows = self.run_cleanup(apply=True, owned_qualification=True)
        self.assertEqual(status, 0)
        self.assertTrue(work.is_file(), rows)
        self.assertEqual(work.read_bytes(), b'work the install did not release')
        self.assertFalse(any(row.get('action') == 'trash_move' for row in rows))

    def test_release_done_rechecks_previously_released_reopened_ticket(self):
        workspace = self.item('reopened')
        self.mark_bound(workspace, self.project, self.ticket_id, released=True)
        status, rows, calls = self.cli_release('active')
        self.assertEqual(status, 0)
        self.assertTrue(any(method == 'task_get' for method, _ in calls), rows)
        row, = [row for row in rows if row.get('path') == str(workspace)]
        self.assertEqual(row['action'], 'kept')
        self.assertNotIn('authority', row)

    def test_release_done_never_releases_duplicate_display_key_in_another_project(self):
        own = self.item('current')
        other = self.item('other', host='-Users-Other-Checklist')
        self.mark_bound(own, self.project, self.ticket_id)
        self.mark_bound(other, self.other_project, self.other_ticket)
        status, rows, _ = self.cli_release('done')
        self.assertEqual(status, 0)
        self.assertTrue(cleanup.read_marker(own)['released'], rows)
        self.assertFalse(cleanup.read_marker(other)['released'], rows)

    def test_release_done_checks_immutable_ticket_id_even_in_same_project(self):
        workspace = self.item('reused-key')
        self.mark_bound(workspace, self.project, self.ticket_id)
        status, rows, _ = self.cli_release('done', response_ticket=self.other_ticket)
        self.assertEqual(status, 0)
        self.assertFalse(cleanup.read_marker(workspace)['released'], rows)

    def test_install_apply_uses_only_matching_fresh_authority(self):
        done = self.item('verified-done')
        stale = self.item('changed-after-release')
        ambiguous = self.item('legacy-ticket-release')
        unmarked = self.item('idle-unmarked')
        for path in (done, stale, ambiguous, unmarked):
            self.write(path, 'work', b'fixture payload')
        self.mark_bound(done, self.project, self.ticket_id)
        self.mark_bound(stale, self.project, self.ticket_id)
        cleanup.write_marker(ambiguous, 'session', 'legacy workspace', tickets=['CL-1'])
        cleanup.write_marker(ambiguous, 'session', release=True, released_for_tickets=['CL-1'])

        status, releases, _ = self.cli_release('done')
        self.assertEqual(status, 0, releases)
        authority = {row['path']: row['authority'] for row in releases if 'authority' in row}
        self.assertEqual(set(authority), {str(done), str(stale)})
        # A different marker at the same path represents a different decision,
        # even if the owning session has explicitly released it again.
        cleanup.write_marker(stale, 'session', 're-registered')
        cleanup.write_marker(stale, 'session', release=True)
        self.now = time.time() + 8 * 86400
        def status_reader(keys):
            return {key: {'project_id': self.project, 'id': self.ticket_id, 'status_category': 'done'}
                    for key in keys}

        status, rows = self.run_cleanup(apply=True, owned_qualification=True, install_authority=authority,
                                        ticket_status_reader=status_reader)
        self.assertEqual(status, 1)
        self.assertEqual([row['source'] for row in rows if row['action'] == 'trash_move'], [str(done)])
        self.assertTrue(all((path / 'work').exists() for path in (stale, ambiguous, unmarked)))
        self.assertIn('workspace identity changed',
                      next(row['reason'] for row in rows if row.get('path') == str(stale)))

    def test_install_apply_retains_outer_release_when_nested_ticket_reopened(self):
        outer = self.item('released-parent')
        child = outer / 'reopened-child'
        payload = self.write(child, 'new-work', b'open ticket work')
        cleanup.write_marker(outer, 'session', 'parent')
        cleanup.write_marker(outer, 'session', release=True)
        self.mark_bound(child, self.project, self.ticket_id, released=True)

        code, releases, _ = self.cli_release('active')
        self.assertEqual(code, 0)
        authority = {row['path']: row['authority'] for row in releases if 'authority' in row}
        self.assertEqual(set(authority), {str(outer)})
        self.now = time.time() + 8 * 86400
        code, rows = self.run_cleanup(apply=True, owned_qualification=True, install_authority=authority)
        self.assertTrue(payload.exists(), 'outer move bypassed the nested release authority')
        self.assertEqual(code, 0)
        self.assertIn('nested release authority unresolved', rows[-1]['reason'])

    def test_install_release_keeps_same_session_copy_of_explicit_owner_release(self):
        original = self.item('original')
        copied = self.item('copied')
        cleanup.write_marker(original, 'session', 'original')
        cleanup.write_marker(original, 'session', release=True)
        (copied / cleanup.WORKSPACE_MARKER).write_bytes((original / cleanup.WORKSPACE_MARKER).read_bytes())
        self.write(copied, 'work', b'new fixture work')

        code, releases, _ = self.cli_release('done')
        self.assertEqual(code, 0)
        authority = {row['path']: row['authority'] for row in releases if 'authority' in row}
        self.assertEqual(set(authority), {str(original)}, 'copied marker reused original owner authority')
        reason = next(row['reason'] for row in releases if row.get('path') == str(copied))
        self.assertIn('directory identity', reason)

    def test_r1_ticket_reopened_after_staging_preserves_install_workspace(self):
        root = self.item('reopened-after-planning')
        payload = self.write(root, 'work', b'preserve reopened ticket')
        self.mark_bound(root, self.project, self.ticket_id)
        code, reports, _ = self.cli_release('done')
        self.assertEqual(code, 0)
        authority = {r['path']: r['authority'] for r in reports if 'authority' in r}
        self.assertEqual(set(authority), {str(root)})
        stage = cleanup.ScratchTrash.stage
        real_clean = cleanup.clean
        status = 'done'
        statuses = []

        def reopen(trash, path):
            nonlocal status
            staged = stage(trash, path)
            status = 'active'
            return staged

        def reader(keys):
            statuses.append(status)
            return {key: {'project_id': self.project, 'id': self.ticket_id,
                          'status_category': status} for key in keys}

        args = self.cli() + ['--apply', '--installing-session', '20']
        out = io.StringIO()
        with patch.object(sys, 'argv', args), patch.object(sys, 'stdin', io.StringIO(json.dumps(authority))), \
             patch.dict(os.environ, CHECKLIST_TRASH_DIR=str(self.trash)), redirect_stdout(out), \
             patch.object(cleanup, 'cli_status_reader', return_value=reader), \
             patch.object(cleanup, 'git_objects', return_value=self.objects), \
             patch.object(cleanup, 'clean', side_effect=lambda *a, **kw: real_clean(
                 *a, **kw, process_reader=lambda: [], clock=lambda: self.now)), \
             patch.object(cleanup.ScratchTrash, 'stage', new=reopen):
            cleanup.main()
        rows = [json.loads(line) for line in out.getvalue().splitlines()]
        self.assertTrue(payload.is_file(), rows)
        self.assertIn('active', statuses)
        self.assertIn('open or unknown ticket status', rows[-1]['reason'])
        self.assertFalse(any(row.get('action') == 'trash_move' for row in rows))

    def test_c1_bound_owner_release_rechecks_reopened_ticket_in_root_and_nested_paths(self):
        for layout in ('install root', 'install nested', 'manual root'):
            with self.subTest(layout=layout):
                root = self.item('owner-release-' + layout.replace(' ', '-'))
                bound = root / 'qa/registered-ticket' if layout == 'install nested' else root
                payload = self.write(bound, 'handoff.txt', b'only copy of fixture work')
                binding = {'project_id': self.project, 'tickets': {'CL-1': self.ticket_id}}
                cleanup.write_marker(root, 'session', 'owner workspace')
                cleanup.write_marker(bound, 'session', 'ticket workspace', tickets=['CL-1'],
                                     ticket_binding=binding)
                for folder in {root, bound}:
                    cleanup.write_marker(folder, 'session', release=True)
                calls = []
                status = 'done'

                def reader(keys):
                    calls.append((status, tuple(keys)))
                    return {key: {'project_id': self.project, 'id': self.ticket_id,
                                  'status_category': status} for key in keys}

                with redirect_stdout(io.StringIO()) as output:
                    self.assertEqual(cleanup.release_finished(sorted({root, bound}), 'session', reader,
                                                              installing=True), 0)
                releases = list(map(json.loads, output.getvalue().splitlines()))
                authority = {row['path']: row['authority'] for row in releases}
                status = 'active'
                installing = layout.startswith('install')
                _, rows = self.run_cleanup(apply=True, owned_qualification=installing,
                                           install_authority=authority if installing else None,
                                           ticket_status_reader=reader)
                self.assertTrue(payload.is_file(), rows)
                self.assertEqual(payload.read_bytes(), b'only copy of fixture work')
                self.assertIn(('active', ('CL-1',)), calls)
                self.assertFalse(any(row['action'] == 'trash_move' and row['source'] == str(root)
                                     for row in rows))
                self.assertIn('open or unknown ticket status: CL-1',
                              next(row['reason'] for row in rows if row.get('path') == str(root)))
                root.rename(self.root / ('retained-' + root.name))

    def test_c1_ticket_reopened_during_final_process_sample_is_retained(self):
        root = self.item('just-before-rename')
        payload = self.write(root, 'handoff.txt', b'only copy of fixture work')
        self.mark_bound(root, self.project, self.ticket_id, released=True)
        status = 'done'
        queried = []

        def reader(keys):
            queried.append(status)
            return {key: {'project_id': self.project, 'id': self.ticket_id,
                          'status_category': status} for key in keys}

        def processes():
            nonlocal status
            if queried:
                status = 'active'
            return []

        _, rows = self.run_cleanup(apply=True, ticket_status_reader=reader, process_reader=processes)
        self.assertTrue(payload.is_file(), rows)
        self.assertIn('active', queried)
        self.assertFalse(any(row['action'] == 'trash_move' for row in rows))

    def test_c1_bound_canceled_owner_release_reaches_trash(self):
        root = self.item('owner-released-canceled')
        self.write(root, 'handoff.txt', b'finished fixture work')
        self.mark_bound(root, self.project, self.ticket_id)
        cleanup.write_marker(root, 'session', release=True)
        calls = []

        def reader(keys):
            calls.extend(keys)
            return {key: {'project_id': self.project, 'id': self.ticket_id,
                          'status_category': 'canceled'} for key in keys}

        status, rows = self.run_cleanup(apply=True, ticket_status_reader=reader)
        self.assertEqual(status, 0, rows)
        move, = [row for row in rows if row['action'] == 'trash_move']
        self.assertFalse(root.exists())
        self.assertEqual((Path(move['trash']) / 'handoff.txt').read_bytes(), b'finished fixture work')
        self.assertEqual(calls, ['CL-1', 'CL-1'])

    def test_apply_ticket_recheck_cannot_invalidate_other_move_protections(self):
        for changed in ('installed identity', 'stage journal'):
            with self.subTest(changed=changed):
                root = self.item('ticket-' + changed.replace(' ', '-'))
                payload = self.write(root, 'payload', b'original work')
                cleanup.write_marker(root, 'session', 'bound release', tickets=['CL-1'],
                                     ticket_binding={'project_id': self.project, 'tickets': {'CL-1': self.ticket_id}})
                cleanup.write_marker(root, 'session', release=True, released_for_tickets=['CL-1'])
                old_installed = self.installed.read_bytes()
                old_journal = None

                def status_reader(keys):
                    nonlocal old_journal
                    if changed == 'installed identity':
                        self.installed.write_text(json.dumps({'source_fingerprint': 'b' * 64}))
                    else:
                        journal = cleanup.stage_records_path()
                        old_journal = journal.read_bytes()
                        with journal.open('ab') as output:
                            output.write(b'{"torn":')
                    return {key: {'project_id': self.project, 'id': self.ticket_id, 'status_category': 'done'}
                            for key in keys}

                try:
                    code, rows = self.run_cleanup(apply=True, ticket_status_reader=status_reader)
                    self.assertTrue(payload.is_file(), rows)
                    self.assertEqual(code, 1)
                    self.assertFalse(any(row['action'] == 'trash_move' for row in rows))
                    self.assertIn('installed round changed' if changed == 'installed identity'
                                  else 'journal changed', json.dumps(rows))
                finally:
                    self.installed.write_bytes(old_installed)
                    if old_journal is not None:
                        cleanup.stage_records_path().write_bytes(old_journal)
                    if root.exists():
                        root.rename(self.root / ('parked-' + changed.replace(' ', '-')))

    def test_final_gate_compares_entry_names_even_when_directory_stamp_matches(self):
        root = self.item('late-entry')
        payload = self.write(root, 'src/work', b'original work')
        self.mark_bound(root, self.project, self.ticket_id, released=True)
        staged_root = None
        reads = 0
        directory = cleanup.path_stamp(payload.parent)
        stage = cleanup.ScratchTrash.stage
        stamp = cleanup.metadata_stamp

        def stage_root(trash, source):
            nonlocal staged_root
            staged_root = stage(trash, source)
            return staged_root

        def keep_directory_metadata(metadata):
            if (metadata.st_dev, metadata.st_ino) == directory[:2]:
                return directory
            return stamp(metadata)

        def read_status(keys):
            nonlocal reads
            reads += 1
            if reads == 2:
                self.write(staged_root, 'src/late-edit', b'unique new work')
            return {key: {'project_id': self.project, 'id': self.ticket_id,
                          'status_category': 'done'} for key in keys}

        with patch.object(cleanup.ScratchTrash, 'stage', new=stage_root), \
             patch.object(cleanup, 'metadata_stamp', side_effect=keep_directory_metadata):
            code, rows = self.run_cleanup(apply=True, ticket_status_reader=read_status)
        self.assertEqual(reads, 2, rows)
        self.assertEqual(code, 1, rows)
        self.assertIn('item changed during inspection/Trash moves', rows[-1]['reason'])
        self.assertEqual(payload.read_bytes(), b'original work')
        self.assertEqual((payload.parent / 'late-edit').read_bytes(), b'unique new work')
        self.assertEqual(list(self.trash.iterdir()), [])

    def test_other_marker_write_with_preserved_mtime_restarts_quiet_window(self):
        root = self.item('external-marker-edit')
        payload = self.write(root, 'work', b'keep after recent marker activity')
        cleanup.write_marker(root, 'session', 'owner release')
        cleanup.write_marker(root, 'session', release=True)
        marker = root / cleanup.WORKSPACE_MARKER
        before = marker.stat()
        external = json.loads(marker.read_text())
        external['purpose'] = 'same timestamp, different marker contents'
        marker.write_text(json.dumps(external))
        os.utime(marker, ns=(before.st_atime_ns, before.st_mtime_ns))
        self.now = (before.st_ctime_ns + marker.stat().st_ctime_ns) / 2e9 + cleanup.QUIET_SECONDS
        code, rows = self.run_cleanup(apply=True)
        self.assertEqual(code, 0)
        self.assertTrue(payload.is_file(), rows)
        self.assertIn('changed in the last 45 minutes', rows[-1]['reason'])

    def test_c12_foreign_marker_edit_between_validation_and_rename_keeps_workspace(self):
        root = self.item('marker-writer-during-release')
        payload = self.write(root, 'work', b'workspace with competing marker writer')
        cleanup.write_marker(root, 'session', 'release candidate')
        path = root / cleanup.WORKSPACE_MARKER
        initial = path.stat()
        foreign = cleanup.read_marker(root)
        foreign['purpose'] = 'external editor retained this workspace'
        encode = json.dumps
        edited = False

        with path.open('r+') as writer:
            def edit_after_validation(value, *args, **kwargs):
                nonlocal edited
                if not edited and isinstance(value, dict) and value.get('released') is True:
                    edited = True
                    writer.seek(0)
                    writer.write(encode(foreign) + '\n')
                    writer.truncate()
                    writer.flush()
                    os.utime(writer.fileno(), ns=(initial.st_atime_ns, initial.st_mtime_ns))
                return encode(value, *args, **kwargs)

            with patch.object(cleanup.json, 'dumps', side_effect=edit_after_validation):
                try:
                    cleanup.write_marker(root, 'session', release=True)
                except ValueError as error:
                    self.assertIn('workspace marker changed', str(error))

        self.assertTrue(edited)
        self.now = (initial.st_ctime_ns + path.stat().st_ctime_ns) / 2e9 + cleanup.QUIET_SECONDS
        code, rows = self.run_cleanup(apply=True)
        self.assertEqual(code, 0, rows)
        self.assertTrue(payload.is_file(), rows)
        self.assertFalse(any(row.get('action') == 'trash_move' for row in rows), rows)
        self.assertEqual(cleanup.read_marker(root), foreign)

    def test_c12_uncontested_install_release_exempts_only_its_own_activity(self):
        root = self.item('uncontested-install-release')
        self.write(root, 'work', b'completed work')
        self.mark_bound(root, self.project, self.ticket_id)
        latest = max(max(stamp[4:6]) for stamp in cleanup.inventory(root).values())
        code, releases, _ = self.cli_release('done')
        self.assertEqual(code, 0, releases)
        authority = {row['path']: row['authority'] for row in releases if 'authority' in row}
        released = (root / cleanup.WORKSPACE_MARKER).stat().st_ctime_ns
        self.assertGreater(released, latest)
        self.now = (latest + released) / 2e9 + cleanup.QUIET_SECONDS

        def statuses(keys):
            return {key: {'project_id': self.project, 'id': self.ticket_id, 'status_category': 'done'}
                    for key in keys}

        with patch.object(cleanup, 'OWN_MARKER_WRITES', {}):
            code, rows = self.run_cleanup(apply=True, owned_qualification=True,
                                          install_authority=authority, ticket_status_reader=statuses)
        self.assertEqual(code, 0, rows)
        move, = [row for row in rows if row['action'] == 'trash_move']
        self.assertEqual((Path(move['trash']) / 'work').read_bytes(), b'completed work')

    def test_c12_failed_restore_preserves_old_marker_and_stops_future_cleanup(self):
        root = self.item('release-with-interrupted-restore')
        payload = self.write(root, 'work', b'workspace with interrupted marker exchange')
        cleanup.write_marker(root, 'session', 'held marker')
        path = root / cleanup.WORKSPACE_MARKER
        held = path.read_bytes()
        edited = held.replace(b'held marker', b'foreign edit')
        swap = cleanup.swap_release_marker
        pending = None

        def interrupt(staged, current):
            nonlocal pending
            if pending is not None:
                raise PermissionError(errno.EPERM, 'fixture restore refusal')
            pending = staged
            path.write_bytes(edited)
            swap(staged, current)

        with patch.object(cleanup, 'swap_release_marker', side_effect=interrupt):
            with self.assertRaisesRegex(ValueError, 'preserved at'):
                cleanup.write_marker(root, 'session', release=True)
        self.assertEqual(pending.read_bytes(), edited)
        with self.assertRaisesRegex(ValueError, 'release needs inspection'):
            cleanup.read_marker(root)
        code, rows = self.run_cleanup(apply=True)
        self.assertEqual(code, 1, rows)
        self.assertTrue(payload.is_file(), rows)
        self.assertFalse(any(row['action'] == 'trash_move' for row in rows), rows)
        self.assertEqual(pending.read_bytes(), edited)

    def test_r4_base_owner_release_can_retire_without_remarking(self):
        root = self.item('legacy-owner')
        self.write(root, 'work', b'base release payload')
        # Ticket-free manual release format written at d709732.
        (root / cleanup.WORKSPACE_MARKER).write_bytes(
            b'{"purpose": "base workspace", "released": true, "session_id": "session", "version": 1}\n'
        )
        marker = cleanup.read_marker(root)
        self.assertNotIn('workspace_identity', marker)
        self.assertNotIn('release_origin', marker)

        code, reports, calls = self.cli_release('active')
        self.assertEqual(code, 0)
        self.assertEqual(calls, [])
        authority = {r['path']: r['authority'] for r in reports if 'authority' in r}
        self.assertEqual(set(authority), {str(root)}, reports)
        outcome, rows = self.run_cleanup(apply=True, owned_qualification=True, install_authority=authority)
        self.assertEqual(outcome, 0, rows)
        move, = [row for row in rows if row.get('action') == 'trash_move']
        self.assertFalse(root.exists())
        self.assertEqual((Path(move['trash']) / 'work').read_bytes(), b'base release payload')

    def test_c1_ticket_bearing_legacy_owner_release_retains_without_identity(self):
        root = self.item('legacy-owner-with-ticket')
        payload = self.write(root, 'work', b'possibly open ticket work')
        (root / cleanup.WORKSPACE_MARKER).write_bytes(
            b'{"purpose": "base workspace", "released": true, "session_id": "session", '
            b'"tickets": ["CL-1"], "version": 1}\n'
        )
        status, reports, calls = self.cli_release('active')
        self.assertEqual(status, 0)
        self.assertEqual(calls, [])
        row, = [row for row in reports if row.get('path') == str(root)]
        self.assertNotIn('authority', row)
        self.assertIn('ticket project/identity unresolved', row['reason'])
        _, rows = self.run_cleanup(apply=True)
        self.assertTrue(payload.is_file(), rows)
        self.assertIn('ticket project/identity unresolved', rows[-1]['reason'])

    def test_cli_mark_binds_every_registered_ticket_and_clears_stale_binding(self):
        workspace = self.item('bound-workspace')
        with patch.object(sys, 'argv', self.cli() + ['--mark', str(workspace), '--purpose', 'fixture',
                          '--ticket', 'CL-1', '--project-id', self.project, '--ticket-id', 'CL-1=' + self.ticket_id]), \
             redirect_stdout(io.StringIO()):
            self.assertEqual(cleanup.main(), 0)
        self.assertEqual(cleanup.read_marker(workspace)['ticket_binding'],
                         {'project_id': self.project, 'tickets': {'CL-1': self.ticket_id}})
        cleanup.write_marker(workspace, 'session', 'changed registration', tickets=['CL-2'])
        self.assertNotIn('ticket_binding', cleanup.read_marker(workspace))


class WorkspaceIdentityNamesTests(unittest.TestCase):
    setUp = CleanScratchTests.setUp
    item = CleanScratchTests.item
    write = CleanScratchTests.write
    run_cleanup = CleanScratchTests.run_cleanup

    def assert_native_idle_hold(self, item, payload, reason):
        self.now = time.time() + 8 * 86400
        _, rows = self.run_cleanup(apply=True)
        self.assertFalse(any(row['action'] == 'trash_move' for row in rows), rows)
        self.assertTrue(any(reason in row.get('reason', '') for row in rows), rows)
        self.assertEqual(payload.read_bytes(), b'unique work')
        self.assertEqual(list(self.trash.iterdir()), [])

    def test_uppercase_nested_marker_retains_idle_worker(self):
        item = self.item('idle-worker')
        payload = self.write(item, 'qa/live/continuation.txt', b'unique work')
        cleanup.write_marker(payload.parent, 'session', 'held live work')
        marker = payload.parent / cleanup.WORKSPACE_MARKER
        temporary = marker.rename(marker.with_name('marker-case-temp'))
        upper = temporary.rename(marker.with_name(marker.name.upper()))
        self.assertIn(upper.name, os.listdir(upper.parent))
        if marker.exists():  # On case-insensitive APFS this is the same registration.
            self.assertTrue(marker.samefile(upper))
        self.assert_native_idle_hold(item, payload, 'persistent workspace marker')

    def test_uppercase_nested_receipt_retains_idle_worker(self):
        for label, fingerprint in (('latest', self.fingerprint), ('previous', 'b' * 64)):
            with self.subTest(installed_round=label):
                self.installed = self.write(self.root,
                    'Applications/Checklist.app/Contents/Resources/build-info.json',
                    json.dumps({'source_fingerprint': self.fingerprint}).encode())
                self.write(self.root,
                    'Applications/.Checklist-previous-20261129T120000Z-1.app/Contents/Resources/build-info.json',
                    json.dumps({'source_fingerprint': 'b' * 64}).encode())
                item = self.item('idle-worker-' + label)
                payload = self.write(item, 'qa/live/continuation.txt', b'unique work')
                receipt = self.write(item, 'qa/live/BUILD-INFO.JSON',
                                     json.dumps({'source_fingerprint': fingerprint}).encode())
                if receipt.with_name('build-info.json').exists():
                    self.assertTrue(receipt.samefile(receipt.with_name('build-info.json')))
                self.assert_native_idle_hold(item, payload, f'{label} installed round')

    def test_unresolved_receipt_fingerprint_retains_idle_qualification(self):
        for label, value in (('missing', {}), ('ill-typed', {'source_fingerprint': 123}),
                             ('noncanonical', {'source_fingerprint': 'g' * 64})):
            with self.subTest(fingerprint=label):
                item = self.item(label + '-qualification', qualification=True)
                payload = self.write(item, 'continuation.txt', b'unique work')
                self.write(item, 'build-info.json', json.dumps(value).encode())
                self.assert_native_idle_hold(item, payload, 'unreadable build identity')


class ScratchProtectionMatrixTests(unittest.TestCase):
    setUp = CleanScratchTests.setUp
    item = CleanScratchTests.item
    write = CleanScratchTests.write
    run_cleanup = CleanScratchTests.run_cleanup
    git = scratch_fixtures.GitCheckoutRetirementTests.git

    # Idle eligibility is tested in both storage roots. The other paths can
    # each enclose every protection, even if the root itself is unmarked.
    # For the journal, round and process checks, test each distinct input.
    routes = ('idle-session', 'idle-qualification', 'copied-lane', 'fixtures',
              'marker-release', 'unsynced-trash', 'install-apply')
    protections = (
        ('held marker', 'persistent workspace marker'),
        ('copied marker with unique edits', 'persistent workspace marker'),
        ('uppercase held marker', 'persistent workspace marker'),
        ('reopened ticket', 'CL-2'),
        ('reopened owner-release ticket', 'CL-2'),
        ('recorded stage', 'recovery'),
        ('unreadable journal', 'journal'),
        ('truncated journal', 'journal'),
        ('untrusted stage parent', 'journal'),
        ('installed copy', 'latest installed round'),
        ('uppercase installed copy', 'latest installed round'),
        ('rollback copy', 'previous installed round'),
        ('missing fingerprint', 'unreadable build identity'),
        ('invalid fingerprint', 'unreadable build identity'),
        ('hidden Git edit', 'assume-unchanged'),
        ('open file', 'running process'),
        ('current directory', 'running process'),
        ('recent write', 'last 45 minutes'),
    )
    project = '00000000-0000-0000-0000-000000000101'
    tickets = {
        'CL-1': '00000000-0000-0000-0000-000000000103',
        'CL-2': '00000000-0000-0000-0000-000000000104',
    }
    previous = 'b' * 64

    def case_root(self, name):
        case = self.root / name
        self.now = time.time() + 7200
        self.fingerprint = 'a' * 64
        self.sessions = case / 'sessions'
        self.qualification = case / 'qualification'
        self.repo = case / 'retained'
        self.trash = case / 'trash'
        for location in (self.sessions, self.qualification, self.repo, self.trash):
            location.mkdir(parents=True)
        applications = case / 'Applications'
        self.installed = self.identity(applications / 'Checklist.app/Contents/Resources',
                                       self.fingerprint)
        self.identity(applications / '.Checklist-previous-20261129T120000Z-1.app/Contents/Resources',
                      self.previous)
        return case

    def identity(self, folder, fingerprint):
        data = json.dumps({'source_fingerprint': fingerprint}).encode()
        return self.write(folder, 'build-info.json', data)

    def copy_release_lane(self, item):
        self.fingerprint, _, _ = capture_pair(self, item)
        self.identity(self.installed.parent, self.fingerprint)

    def add_fixture_copies(self, item):
        original = self.sessions.parent / 'fixture-origin'
        original.mkdir()
        cleanup.write_marker(original, 'fixture-session', 'test')
        fixture = item / 'fixtures/checklist-clean-scratch-test-matrix01'
        marker = (original / cleanup.WORKSPACE_MARKER).read_bytes()
        self.write(fixture, 'held-copy/' + cleanup.WORKSPACE_MARKER, marker)
        self.write(fixture, 'trash/.src.checklist-retiring-' + '1' * 32 + '/payload')

    def mark_ticket(self, root, key):
        cleanup.write_marker(root, 'session', 'bound matrix fixture', tickets=[key],
                             ticket_binding={'project_id': self.project, 'tickets': {key: self.tickets[key]}})

    def release_tickets(self, roots, read_status):
        output = io.StringIO()
        with redirect_stdout(output):
            self.assertEqual(cleanup.release_finished(roots, 'session', read_status, installing=True), 0)
        rows = [json.loads(line) for line in output.getvalue().splitlines()]
        self.assertEqual({row['path'] for row in rows if 'authority' in row}, set(map(str, roots)), rows)
        return {row['path']: row['authority'] for row in rows}

    def pending_stage(self, item, protection):
        # Create the staged inode and its record through the native staging API.
        # Never ask ScratchTrash for a destination beyond the fixture.
        payload = self.write(item, 'fixtures/checklist-clean-scratch-test-matrix/live-stage/work')
        stage = cleanup.ScratchTrash().stage(payload.parent)
        journal = cleanup.stage_records_path()
        if protection == 'unreadable journal':
            journal.chmod(0o200)
        elif protection == 'truncated journal':
            with journal.open('ab') as output:
                output.write(b'{"unfinished":')
        elif protection == 'untrusted stage parent':
            # A well-shaped record with a bad parent must keep even a stage
            # whose current name no longer matches the recorded staging name.
            record, = cleanup.read_stage_records().values()
            record['source_parent'] = ['invalid']
            journal.write_text(json.dumps(record) + '\n')
            stage = stage.rename(stage.with_name('observed-stage-renamed'))
        return stage / payload.name

    def run_cell(self, route, protection, name, *, at_final_gate=False):
        case = self.case_root(name)
        statuses = dict.fromkeys(self.tickets, 'done')
        queried = set()
        sync = cleanup.sync_directory
        sync_denials = []

        def read_status(keys):
            queried.update(keys)
            return {key: {'project_id': self.project, 'id': self.tickets[key],
                          'status_category': statuses[key]} for key in keys}

        def deny_trash_sync(path):
            if path == self.trash:
                sync_denials.append(path)
                raise PermissionError(errno.EPERM, 'fixture Trash sync denial')
            return sync(path)

        with ExitStack() as stack:
            stack.enter_context(patch.object(cleanup.publication, 'publication_path',
                                             return_value=case / 'publication.lock'))
            stack.enter_context(patch.dict(os.environ, CHECKLIST_TRASH_DIR=str(self.trash)))
            if route == 'unsynced-trash':
                stack.enter_context(patch.object(cleanup, 'sync_directory', side_effect=deny_trash_sync))

            install = route == 'install-apply'
            unmarked = route.startswith('idle-')
            item = self.item('worker', qualification=route == 'idle-qualification')
            payload = self.write(item, 'evidence.txt', b'original work')
            if route == 'copied-lane':
                self.copy_release_lane(item)
            elif route == 'fixtures':
                self.add_fixture_copies(item)
            if install:
                self.mark_ticket(item, 'CL-1')
            elif not unmarked:
                cleanup.write_marker(item, 'session', 'owner will release')

            ticket_roots = [item] if install else []
            observed = []
            pending = None
            unique_edit = None
            gate_calls = []
            if at_final_gate:
                final_gate = cleanup.final_trash_move

                def inject(**gate):
                    nonlocal observed, pending
                    original, staged = gate['roots']
                    self.assertEqual(original, item)
                    self.assertFalse(item.exists())
                    gate_calls.append(staged)
                    if protection == 'held marker':
                        cleanup.write_marker(staged, 'session', 'late workspace hold')
                    elif protection == 'new entry':
                        self.write(staged, 'new-work', b'unique new work')
                    elif protection == 'recorded stage':
                        pending = item / self.pending_stage(staged, protection).relative_to(staged)
                    elif protection in {'installed copy', 'rollback copy'}:
                        fingerprint = self.previous if protection == 'rollback copy' else self.fingerprint
                        self.identity(staged / 'qa/late-qualified', fingerprint)
                    elif protection == 'linked Git state':
                        self.write(staged, '.git', b'gitdir: /fixture/external-git')
                    elif protection in {'open file', 'current directory'}:
                        if protection == 'open file':
                            handle = stack.enter_context((staged / payload.name).open('rb'))
                            info = os.fstat(handle.fileno())
                        else:
                            info = staged.stat()
                        observed = cleanup.ProcessSnapshot((), [(info.st_dev, info.st_ino)])
                    elif protection == 'reopened ticket':
                        statuses['CL-1'] = 'active'
                    return final_gate(**gate)

                stack.enter_context(patch.object(cleanup, 'final_trash_move', side_effect=inject))
            elif protection in {'held marker', 'uppercase held marker'}:
                hold = item / 'qa/tmp/open-work'
                hold.mkdir(parents=True)
                cleanup.write_marker(hold, 'session', 'real held workspace')
                if protection == 'uppercase held marker':
                    marker = hold / cleanup.WORKSPACE_MARKER
                    temporary = marker.rename(hold / 'marker-case-temp')
                    temporary.rename(hold / marker.name.upper())
            elif protection == 'copied marker with unique edits':
                original = self.item('working-copy-origin')
                cleanup.write_marker(original, 'session', 'real held workspace')
                copy_root = self.write(item, 'qa/tmp/investigation/' + cleanup.WORKSPACE_MARKER,
                                       (original / cleanup.WORKSPACE_MARKER).read_bytes()).parent
                unique_edit = self.write(copy_root, 'src/Sources/Edited.swift', b'only copy of edit')
            elif protection in {'reopened ticket', 'reopened owner-release ticket'}:
                nested = item / 'qa/child/ticket-work'
                nested.mkdir(parents=True)
                self.mark_ticket(nested, 'CL-2')
                if protection == 'reopened owner-release ticket':
                    cleanup.write_marker(nested, 'session', release=True)
                ticket_roots.append(nested)
            elif protection in {'recorded stage', 'unreadable journal', 'truncated journal',
                                'untrusted stage parent'}:
                pending = self.pending_stage(item, protection)
            elif protection in {'installed copy', 'uppercase installed copy', 'rollback copy'}:
                fingerprint = self.previous if protection == 'rollback copy' else self.fingerprint
                receipt = self.identity(item / 'qa/registered-round', fingerprint)
                if protection == 'uppercase installed copy':
                    temporary = receipt.rename(receipt.with_name('receipt-case-temp'))
                    temporary.rename(receipt.with_name(receipt.name.upper()))
            elif protection in {'missing fingerprint', 'invalid fingerprint'}:
                identity = {} if protection == 'missing fingerprint' else {'source_fingerprint': 123}
                self.write(item, 'qa/registered-round/build-info.json', json.dumps(identity).encode())
            elif protection == 'hidden Git edit':
                self.git(item, 'init', '-q', '--template=')
                self.git(item, 'add', '--', payload.name)
                self.git(item, 'commit', '-qm', 'fixture work')
                self.git(item, 'update-index', '--assume-unchanged', payload.name)
                payload.write_bytes(b'hidden edit')
            elif protection == 'open file':
                stack.enter_context(payload.open('rb'))
                observed = [payload]
            elif protection == 'current directory':
                # Feed the real scratch directory location as lsof would.
                observed = [item]

            authority = self.release_tickets(ticket_roots, read_status) if ticket_roots else {}
            if not unmarked and not install:
                before = max(max(stamp[4:6]) for stamp in cleanup.inventory(item).values())
                cleanup.write_marker(item, 'session', release=True)
                after = (item / cleanup.WORKSPACE_MARKER).stat().st_ctime_ns
                if route == 'marker-release':
                    self.assertGreater(after, before)
                    self.now = (before + after) / 2e9 + cleanup.QUIET_SECONDS
                    # Without the marker-only exception, the release itself is still recent.
                    self.assertLess(self.now - after / 1e9, cleanup.QUIET_SECONDS)
            if route != 'marker-release':
                self.now = time.time() + (8 * 86400 if unmarked else 7200)
            if protection == 'recent write':
                os.utime(payload, (self.now - 1, self.now - 1))
            statuses['CL-2'] = 'active'
            queried.clear()
            identity = cleanup.workspace_identity(item)
            try:
                code, rows = self.run_cleanup(apply=True, process_reader=lambda: observed,
                                              owned_qualification=install,
                                              install_authority=authority if install else None,
                                              ticket_status_reader=read_status)
            finally:
                if protection == 'unreadable journal':
                    cleanup.stage_records_path().chmod(0o600)

            moves = [row for row in rows if row['action'] == 'trash_move']
            if protection is None:
                self.assertEqual(code, 0, rows)
                self.assertEqual([row['source'] for row in moves], [str(item)], rows)
                self.assertFalse(item.exists())
                self.assertEqual((Path(moves[0]['trash']) / payload.name).read_bytes(), b'original work')
                if route == 'unsynced-trash':
                    self.assertEqual(sync_denials, [self.trash])
                    self.assertEqual(moves[0]['durability'], 'unsynced')
                    self.assertEqual(cleanup.read_stage_records(), {})
            else:
                self.assertEqual(moves, [], rows)
                self.assertTrue(item.is_dir(), rows)
                self.assertEqual(cleanup.workspace_identity(item), identity)
                if pending is not None:
                    self.assertEqual(pending.read_bytes(), b'generated')
                if unique_edit is not None:
                    self.assertEqual(unique_edit.read_bytes(), b'only copy of edit')
                expected = b'hidden edit' if protection == 'hidden Git edit' else b'original work'
                self.assertEqual(payload.read_bytes(), expected)
                self.assertEqual(list(self.trash.iterdir()), [])
                if not at_final_gate and protection in {'reopened ticket', 'reopened owner-release ticket'}:
                    self.assertIn('CL-2', queried, 'apply did not query the nested bound ticket')
                if route == 'unsynced-trash':
                    # EPERM is handled after a successful rename, never as eligibility.
                    self.assertEqual(sync_denials, [])
                if at_final_gate:
                    self.assertEqual(len(gate_calls), 1, rows)
                    if protection == 'new entry':
                        self.assertEqual((item / 'new-work').read_bytes(), b'unique new work')
                    if protection == 'reopened ticket':
                        self.assertIn('CL-1', queried)

            return [row for row in rows if row.get('path') in (None, str(item))]

    def test_generated_protection_matrix(self):
        cells = [(route, protection, reason) for route in self.routes
                 for protection, reason in self.protections]
        self.assertEqual(len(cells), 126)
        for index, (route, protection, reason) in enumerate(cells):
            with self.subTest(route=route, protection=protection):
                rows = self.run_cell(route, protection, f'cell-{index:02d}')
                self.assertTrue(any(reason in row.get('reason', '') for row in rows), rows)

    def test_shared_final_gate_retains_late_scratch_protections(self):
        protections = (
            ('held marker', 'workspace ownership/release changed'),
            ('new entry', 'item changed'),
            ('recorded stage', 'recovery'),
            ('installed copy', 'latest installed round'),
            ('rollback copy', 'previous installed round'),
            ('linked Git state', 'linked Git metadata'),
            ('open file', 'running process'),
            ('current directory', 'running process'),
        )
        cells = [(route, protection, reason)
                 for route in self.routes for protection, reason in protections]
        cells.append(('install-apply', 'reopened ticket', 'CL-1'))
        self.assertEqual(len(cells), 57)
        for index, (route, protection, reason) in enumerate(cells):
            with self.subTest(route=route, protection=protection):
                rows = self.run_cell(route, protection, f'late-cell-{index:02d}', at_final_gate=True)
                if route == 'fixtures' and protection == 'new entry':
                    reason = 'recovery'
                decisions = [entry for row in rows for entry in (row, *row.get('errors', []))]
                self.assertTrue(any(reason in entry.get('reason', '') for entry in decisions), rows)

    def test_matrix_controls_reach_each_native_move_path(self):
        for route in self.routes:
            with self.subTest(route=route):
                rows = self.run_cell(route, None, 'control-' + route)
                move, = (row for row in rows if row['action'] == 'trash_move')
                summary, = (row for row in rows if row['action'] == 'trashed')
                self.assertGreaterEqual(move['residual_window_ms'], 0)
                self.assertGreaterEqual(move['final_gate_ms'], move['residual_window_ms'])
                timing = {key: move[key] for key in ('final_gate_ms', 'residual_window_ms')}
                self.assertEqual({key: summary['destinations'][0][key] for key in timing}, timing)
                print(json.dumps({'fixture': route, **timing}))

    def test_generated_move_boundary_matrix(self):
        cells = (
            ('owner release', 'reopen during preflight process scan', self.assert_ticket_reopens_during_preflight_scan),
            ('copied lane', 'counterpart changes during final ticket read', self.assert_final_gate_holds_changed_counterpart),
            ('marker release', 'root touch during marker swap', self.assert_root_touch_during_marker_exchange),
            ('owner release', 'read-only open during final ticket read', self.assert_open_during_final_ticket_read),
            ('split build round', 'new shared receipt during final ticket read', self.assert_shared_receipt_during_final_ticket_read),
        )
        for route, protection, check in cells:
            with self.subTest(route=route, protection=protection):
                check()

    def assert_open_during_final_ticket_read(self):
        self.case_root('file-opens-during-final-ticket-read')
        workspace = self.item('worker')
        content = b'unique work still in use'
        payload = self.write(workspace, 'work.txt', content)
        self.mark_ticket(workspace, 'CL-1')
        cleanup.write_marker(workspace, 'session', release=True)
        staged_payload = None
        reader = None
        reads = 0
        scans = []
        stage = cleanup.ScratchTrash.stage

        def remember_stage(trash, path):
            nonlocal staged_payload
            staged = stage(trash, path)
            self.assertEqual(path, workspace)
            staged_payload = staged / payload.name
            return staged

        def process_reader():
            scans.append(reads)
            if reader is None:
                return []
            self.assertFalse(reader.closed)
            return [staged_payload]

        with ExitStack() as resources:
            def read_status(keys):
                nonlocal reads, reader
                reads += 1
                if reads == 2:
                    stamp = cleanup.path_stamp(staged_payload)
                    reader = resources.enter_context(staged_payload.open('rb'))
                    self.assertEqual(os.fstat(reader.fileno()).st_ino, stamp[1])
                    self.assertEqual(cleanup.path_stamp(staged_payload), stamp)
                return {key: {'project_id': self.project, 'id': self.tickets[key],
                              'status_category': 'done'} for key in keys}

            with patch.object(cleanup.ScratchTrash, 'stage', new=remember_stage):
                code, rows = self.run_cleanup(apply=True, ticket_status_reader=read_status,
                                              process_reader=process_reader)
            self.assertEqual(reads, 2, rows)
            self.assertIsNotNone(reader)
            self.assertFalse(reader.closed)
            self.assertEqual(reader.read(), content)
            moves = [row for row in rows if row['action'] == 'trash_move']
            if moves:
                move, = moves
                self.assertEqual(move['source'], str(workspace))
                self.assertEqual((Path(move['trash']) / payload.name).stat().st_ino,
                                 os.fstat(reader.fileno()).st_ino)
            self.assertTrue(payload.is_file(), {'process_samples_after_ticket_reads': scans, 'moves': moves})
            self.assertEqual(payload.stat().st_ino, os.fstat(reader.fileno()).st_ino)
        self.assertEqual(payload.read_bytes(), content)
        self.assertEqual(moves, [])
        self.assertEqual(list(self.trash.iterdir()), [])
        self.assertEqual(scans[-1], 2)
        self.assertEqual(code, 1, rows)
        self.assertIn('running process began using item', rows[-1]['reason'])

    def assert_shared_receipt_during_final_ticket_read(self, rollback=False):
        label = 'rollback' if rollback else 'current'
        self.case_root(f'shared-{label}-receipt-during-final-ticket-read')
        fingerprint = self.previous if rollback else self.fingerprint
        round_root = self.item('split-build-round')
        (round_root / '.build').mkdir()
        worker = round_root / 'worker'
        content = b'unique shared-round work'
        payload = self.write(worker, 'work.txt', content)
        self.mark_ticket(worker, 'CL-1')
        cleanup.write_marker(worker, 'session', release=True)
        reads = 0
        receipt = None

        def read_status(keys):
            nonlocal reads, receipt
            reads += 1
            if reads == 2:
                receipt = self.identity(round_root / '.build' / label, fingerprint)
            return {key: {'project_id': self.project, 'id': self.tickets[key],
                          'status_category': 'done'} for key in keys}

        code, rows = self.run_cleanup(apply=True, ticket_status_reader=read_status)
        self.assertEqual(reads, 2, rows)
        self.assertIsNotNone(receipt)
        self.assertEqual(json.loads(receipt.read_text()), {'source_fingerprint': fingerprint})
        moves = [row for row in rows if row['action'] == 'trash_move']
        if moves:
            move, = moves
            self.assertEqual(move['source'], str(worker))
            self.assertEqual((Path(move['trash']) / payload.name).read_bytes(), content)
        self.assertTrue(payload.is_file(), moves)
        self.assertEqual(payload.read_bytes(), content)
        self.assertEqual(moves, [])
        self.assertEqual(list(self.trash.iterdir()), [])
        self.assertEqual(code, 1, rows)
        self.assertIn('shared round contents changed', rows[-1]['reason'])

    def test_final_gate_retains_shared_rollback_receipt_during_final_ticket_read(self):
        self.assert_shared_receipt_during_final_ticket_read(rollback=True)

    def assert_ticket_reopens_during_preflight_scan(self):
        self.case_root('ticket-reopens-during-preflight-process-scan')
        item = self.item('worker')
        payload = self.write(item, 'handoff.txt', b'unique fixture payload')
        self.mark_ticket(item, 'CL-1')
        cleanup.write_marker(item, 'session', release=True)
        status = 'done'
        statuses = []
        late_scans = []

        def read_status(keys):
            statuses.append(status)
            return {key: {'project_id': self.project, 'id': self.tickets[key],
                          'status_category': status} for key in keys}

        def process_reader():
            nonlocal status
            if statuses:
                late_scans.append(len(statuses))
                # The last preflight scan precedes the final ticket read.
                # The final process scan starts the accepted residual window.
                if len(statuses) == 1:
                    status = 'active'
            return []

        code, rows = self.run_cleanup(apply=True, ticket_status_reader=read_status, process_reader=process_reader)
        self.assertEqual(late_scans, [1], rows)
        self.assertFalse(any(row.get('action') == 'trash_move' for row in rows), rows)
        self.assertEqual(payload.read_bytes(), b'unique fixture payload')
        self.assertEqual(list(self.trash.iterdir()), [])
        self.assertEqual(statuses, ['done', 'active'])
        self.assertEqual(code, 1, rows)
        self.assertIn('open or unknown ticket status', rows[-1]['reason'])

    def assert_final_gate_holds_changed_counterpart(self, rollback=False):
        case = self.case_root('counterpart-changes-during-final-ticket-read')
        item = self.item('worker')
        payload = self.write(item, 'handoff.txt', b'unique fixture payload')
        fingerprint, counterpart, local = capture_pair(self, item)
        if rollback:
            self.identity(case / 'Applications/.Checklist-previous-20261129T120000Z-1.app/Contents/Resources',
                          fingerprint)
        else:
            self.identity(self.installed.parent, fingerprint)
        self.mark_ticket(item, 'CL-1')
        cleanup.write_marker(item, 'session', release=True)
        reads = []
        relative = 'source/Sources/File.swift'
        local_source = (local / relative).read_bytes()

        def read_status(keys):
            reads.append(tuple(keys))
            if len(reads) == 2:
                self.write(counterpart, relative, b'damaged during the final ticket call')
            return {key: {'project_id': self.project, 'id': self.tickets[key],
                          'status_category': 'done'} for key in keys}

        code, rows = self.run_cleanup(apply=True, ticket_status_reader=read_status)
        self.assertEqual(reads, [('CL-1',), ('CL-1',)], rows)
        self.assertEqual((counterpart / relative).read_bytes(), b'damaged during the final ticket call')
        self.assertFalse(any(row.get('action') == 'trash_move' for row in rows), rows)
        self.assertEqual(payload.read_bytes(), b'unique fixture payload')
        self.assertEqual((local / relative).read_bytes(), local_source)
        self.assertEqual(list(self.trash.iterdir()), [])
        self.assertEqual(code, 1, rows)
        self.assertIn('previous installed round' if rollback else 'latest installed round', rows[-1]['reason'])

    def test_final_gate_retains_rollback_counterpart_changed_during_final_ticket_read(self):
        self.assert_final_gate_holds_changed_counterpart(rollback=True)

    def test_documented_final_gate_limit_counterpart_change_after_check_can_move(self):
        self.case_root('counterpart-changes-after-check')
        round_root = self.item('round-with-shared-cache')
        (round_root / '.build').mkdir()
        worker = round_root / 'worker'
        content = b'unique shared-round work'
        self.write(worker, 'work.txt', content)
        fingerprint, counterpart, local = capture_pair(self, worker)
        self.identity(self.installed.parent, fingerprint)
        self.mark_ticket(worker, 'CL-1')
        cleanup.write_marker(worker, 'session', release=True)
        identity = cleanup.workspace_identity(worker)
        capture_file = 'source/Sources/File.swift'
        local_source = (local / capture_file).relative_to(worker)
        original = (worker / local_source).read_bytes()
        damaged = b'damaged during shared scan'
        reads = 0
        scans = 0
        process_samples = []
        confirm = cleanup.confirm_staged_round

        def read_status(keys):
            nonlocal reads
            reads += 1
            return {key: {'project_id': self.project, 'id': self.tickets[key],
                          'status_category': 'done'} for key in keys}

        def update_during_shared_scan(parent, workspaces, *args):
            nonlocal scans
            self.assertEqual(parent, round_root)
            self.assertIsNotNone(workspaces)
            scans += 1
            if scans == 2:
                self.assertEqual(reads, 2)
                self.write(counterpart, capture_file, damaged)
            return confirm(parent, workspaces, *args)

        def sample_processes():
            process_samples.append((reads, scans))
            return []

        with patch.object(cleanup, 'confirm_staged_round', side_effect=update_during_shared_scan):
            code, rows = self.run_cleanup(apply=True, ticket_status_reader=read_status,
                                          process_reader=sample_processes)

        self.assertEqual(code, 0, rows)
        self.assertEqual((reads, scans), (2, 2))
        self.assertEqual(process_samples[-1], (2, 2))
        self.assertEqual((counterpart / capture_file).read_bytes(), damaged)
        move, = (row for row in rows if row['action'] == 'trash_move')
        self.assertEqual(move['source'], str(worker))
        self.assertFalse(worker.exists())
        moved = Path(move['trash'])
        self.assertEqual(moved.parent, self.trash)
        self.assertEqual(cleanup.workspace_identity(moved), identity)
        self.assertEqual((moved / 'work.txt').read_bytes(), content)
        self.assertEqual((moved / local_source).read_bytes(), original)
        self.assertGreater(move['final_gate_ms'], 0)
        self.assertGreaterEqual(move['final_gate_ms'], move['residual_window_ms'])
        summary, = (row for row in rows if row['action'] == 'trashed')
        self.assertEqual(summary['destinations'][0]['final_gate_ms'], move['final_gate_ms'])
        print(json.dumps({'fixture': 'documented-final-gate-limit',
                          'final_gate_ms': move['final_gate_ms'],
                          'residual_window_ms': move['residual_window_ms']}))

    def test_marker_release_matrix_holds_write_at_native_exchange(self):
        self.case_root('marker-release-with-concurrent-write')
        item = self.item('worker')
        payload = self.write(item, 'evidence.txt', b'original work')
        cleanup.write_marker(item, 'session', 'held before release')
        path = item / cleanup.WORKSPACE_MARKER
        original = path.stat()
        contents = path.read_bytes()
        altered = contents.replace(b'held before release', b'work still in use!!')
        self.assertNotEqual(altered, contents)
        self.assertEqual(len(contents), len(altered))
        swap = cleanup.swap_release_marker
        edits = []

        with path.open('r+b') as writer:
            def compete(pending, marker):
                if not edits:
                    writer.write(altered)
                    writer.flush()
                    os.utime(writer.fileno(), ns=(original.st_atime_ns, original.st_mtime_ns))
                    edits.append(os.fstat(writer.fileno()).st_ino)
                return swap(pending, marker)

            with patch.object(cleanup, 'swap_release_marker', side_effect=compete):
                with self.assertRaisesRegex(ValueError, 'workspace marker changed'):
                    cleanup.write_marker(item, 'session', release=True)

        self.assertEqual(edits, [original.st_ino])
        self.assertEqual(path.stat().st_ino, original.st_ino)
        self.assertEqual(path.read_bytes(), altered)
        self.now = (original.st_ctime_ns + path.stat().st_ctime_ns) / 2e9 + cleanup.QUIET_SECONDS
        code, rows = self.run_cleanup(apply=True)
        self.assertEqual(code, 0, rows)
        self.assertEqual(payload.read_bytes(), b'original work')
        self.assertFalse(any(row['action'] == 'trash_move' for row in rows), rows)
        self.assertEqual(list(self.trash.iterdir()), [])

    def assert_root_touch_during_marker_exchange(self):
        self.case_root('marker-release-with-concurrent-root-touch')
        item = self.item('worker')
        payload = self.write(item, 'handoff.txt', b'unique fixture payload')
        cleanup.write_marker(item, 'session', 'owner workspace')
        old_clock = max(max(stamp[4:6]) for stamp in cleanup.inventory(item).values())
        marker = item / cleanup.WORKSPACE_MARKER
        swap = cleanup.swap_release_marker
        recent = None

        def touch_then_swap(pending, current):
            nonlocal recent
            if current == marker and recent is None:
                recent = time.time_ns()
                os.utime(item, ns=(recent, recent))
            return swap(pending, current)

        with patch.object(cleanup, 'swap_release_marker', side_effect=touch_then_swap):
            cleanup.write_marker(item, 'session', release=True)

        self.assertGreater(recent, old_clock)
        self.now = (old_clock + recent) / 2e9 + cleanup.QUIET_SECONDS
        code, rows = self.run_cleanup(apply=True)
        self.assertEqual(code, 0, rows)
        self.assertTrue(payload.is_file(), rows)
        self.assertEqual(payload.read_bytes(), b'unique fixture payload')
        self.assertFalse(any(row['action'] == 'trash_move' for row in rows), rows)
        self.assertEqual(list(self.trash.iterdir()), [])
