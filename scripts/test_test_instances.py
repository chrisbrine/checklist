"""Pure-logic checks for bounded test slots; no installed app or service is touched."""
import importlib.util
import io
import errno
from contextlib import redirect_stdout, redirect_stderr, closing, ExitStack, contextmanager
import itertools
import os
import sqlite3
import stat
from types import SimpleNamespace
import json
from pathlib import Path
import plistlib
import subprocess
import sys
import tempfile
import unicodedata
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'script'))
spec = importlib.util.spec_from_file_location('test_instances', Path(__file__).resolve().parents[1] / 'script/test_instances.py')
harness = importlib.util.module_from_spec(spec)
spec.loader.exec_module(harness)
import publication_lock as publication
import verify_install


def test_directory():
    # Fixture session IDs must not inherit the caller's scratchpad binding.
    # Keep real marker writes (and their ownership checks) in marking cases.
    return tempfile.TemporaryDirectory(dir=os.environ.get('CHECKLIST_TEST_TMPDIR', '/private/tmp'))


def store_fixture(path, schema=0, records=()):
    # Exact table definitions used by SchemaMigrations.baselineSQL/currentSQL.
    sql = """CREATE TABLE metadata(key TEXT PRIMARY KEY, value TEXT NOT NULL);
    CREATE TABLE records(id TEXT PRIMARY KEY, project_id TEXT, type TEXT NOT NULL, revision INTEGER NOT NULL, data TEXT NOT NULL);
    CREATE INDEX records_scope ON records(project_id,type);
    CREATE TABLE commands(principal TEXT NOT NULL, command_id TEXT NOT NULL, digest TEXT NOT NULL, result TEXT NOT NULL, PRIMARY KEY(principal,command_id));
    CREATE TABLE events(seq INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT NOT NULL UNIQUE, project_id TEXT, entity_id TEXT, actor TEXT NOT NULL, kind TEXT NOT NULL, occurred_at TEXT NOT NULL, data TEXT NOT NULL);
    CREATE INDEX events_scope ON events(project_id,entity_id,seq);
    CREATE TABLE cursors(token TEXT PRIMARY KEY, principal TEXT NOT NULL, scope TEXT NOT NULL, sequence INTEGER NOT NULL, incarnation TEXT NOT NULL, created_at REAL NOT NULL);"""
    if schema >= 2: sql = sql.replace(' TEXT', ' TEXT COLLATE checklist_storage_v2')
    identity = {'format_version': 1, 'logical_store_id': '20000000-0000-4000-8000-000000000002',
                'incarnation': '30000000-0000-4000-8000-000000000003', 'database_generation': 1,
                'schema_revision': schema, 'state': 'ready'}
    with closing(sqlite3.connect(path)) as db, db:
        db.create_collation('checklist_storage_v2', lambda a, b: (a.encode() > b.encode()) - (a.encode() < b.encode()))
        db.executescript(sql + f'PRAGMA user_version={schema};')
        if schema: db.execute('INSERT INTO metadata VALUES (?,?)', ('store_identity', json.dumps(identity)))
        for kind, record in records:
            db.execute('INSERT INTO records VALUES (?,?,?,?,?)', (record['id'], record.get('project_id'), kind, record.get('revision', 1), json.dumps(record)))
    return identity


def attachment(path):
    # Shape produced by the actual attachment importer, including retained paths.
    return {'id': 'attachment', 'artifact_id': 'attachment', 'project_id': 'project', 'task_id': 'ticket',
            'name': 'fixture', 'description': '', 'mode': 'managed', 'path': str(path), 'sha256': 'a' * 64,
            'size': 7, 'availability': 'available', 'keep_original': False, 'unlinked': False,
            'revision': 1, 'created_at': '2026-10-20T00:00:00Z', 'author': 'owner:fixture', 'origin': 'human_ui'}


# CL-359: create refuses a slot without tickets; fixtures register CL-359.
_TICKETS = patch.dict(os.environ, CHECKLIST_TICKETS='CL-359')


def setUpModule():
    _TICKETS.start()


def tearDownModule():
    _TICKETS.stop()


class TestInstancesTests(unittest.TestCase):
    def test_relay_options_require_explicit_opt_in_and_support_reset(self):
        for command in ['create', 'start']:
            for options, expected in [([], False if command == 'create' else None),
                                      (['--allow-synthetic-relays'], True),
                                      (['--no-allow-synthetic-relays'], False)]:
                argv = ['test_instances.py', command, '--slot', '4', *options]
                if command == 'create': argv += ['--session-id', 'actual-session']
                with self.subTest(command=command, options=options), patch.object(sys, 'argv', argv), \
                     patch.object(harness, 'checked'), patch.object(harness, 'locked', return_value=ExitStack()), \
                     patch.object(harness, 'caller_session', return_value='actual-session'), \
                     patch.object(harness, command) as action:
                    harness.main()
                    self.assertIs(action.call_args.args[0].allow_synthetic_relays, expected)

    def test_create_accepts_explicit_session_id_with_and_without_replace(self):
        for replace in [False, True]:
            argv = ['test_instances.py', 'create', '--slot', '4', '--session-id', 'actual-session']
            if replace:
                argv.append('--replace')
            with patch.dict(os.environ, {'CODEX_THREAD_ID': '', 'CLAUDE_SESSION_ID': '', 'CLAUDE_CODE_SESSION_ID': '', 'CHECKLIST_SESSION_ID': ''}), \
                 patch.object(sys, 'argv', argv), patch.object(harness, 'checked'), \
                 patch.object(harness, 'locked', return_value=ExitStack()), patch.object(harness, 'create') as create:
                harness.main()
                arguments = create.call_args.args[0]
                self.assertEqual(arguments.session_id, 'actual-session')
                self.assertEqual(arguments.replace, replace)

    def test_start_gui_appearance_option(self):
        for appearance in ['dark', 'light']:
            argv = ['test_instances.py', 'start', '--slot', '4', '--gui', '--appearance', appearance]
            with patch.object(sys, 'argv', argv), patch.object(harness, 'checked'), \
                 patch.object(harness, 'locked', return_value=ExitStack()), patch.object(harness, 'start') as start:
                harness.main()
                arguments = start.call_args.args[0]
                self.assertTrue(arguments.gui)
                self.assertEqual(arguments.appearance, appearance)

    def test_start_rejects_invalid_or_headless_appearance_before_slot_access(self):
        for options in [['--gui', '--appearance', 'auto'], ['--appearance', 'dark'],
                        ['--headless', '--appearance', 'light']]:
            with patch.object(sys, 'argv', ['test_instances.py', 'start', '--slot', '4', *options]), \
                 patch.object(harness, 'checked') as checked, redirect_stderr(io.StringIO()):
                with self.assertRaises(SystemExit) as error: harness.main()
                self.assertEqual(error.exception.code, 2)
                checked.assert_not_called()

    def test_slot_range(self):
        for number in range(1, 5):
            self.assertEqual(harness.slot_number(str(number)), number)
        for invalid in [0, 5, -1, '01', 'x', '', None, True, 1.0]:
            with self.subTest(invalid=invalid), self.assertRaises(ValueError): harness.slot_number(invalid)

    def test_seed_arguments_are_validated_before_slot_changes(self):
        for value in ['empty', 'latest-backup', 'backup:/owned/snapshot', 'restored:/owned/restore/restored-job', 'slot:1', 'slot:4']:
            self.assertEqual(harness.seed_value(value), value)
        for value in ['backup:', 'restored:', 'slot:0', 'slot:5', 'slot:01', 'other']:
            with self.subTest(value=value), self.assertRaises(ValueError): harness.seed_value(value)

    def test_exact_paths_and_names(self):
        for number in range(1, 5):
            p = harness.paths(number)
            self.assertEqual(p['folder'], harness.BASE / f'slot-{number}')
            self.assertEqual(p['data'], p['folder'] / 'data')
            self.assertEqual(p['bundle'], p['folder'] / f'Checklist Test {number}.app')
            self.assertEqual(p['label'], f'org.checklist.test{number}.coordination')
            self.assertEqual(p['identifier'], f'org.checklist.app.test{number}')
            self.assertNotIn('keychain', p)
            self.assertNotEqual(p['data'], harness.LIVE)

    def test_plist_rewrite_preserves_build(self):
        original = {'CFBundleIdentifier': 'org.checklist.app', 'CFBundleVersion': '94', 'CFBundleExecutable': 'ChecklistApp'}
        for number in range(1, 5):
            rewritten = plistlib.loads(plistlib.dumps(harness.rewrite_info(original, number)))
            self.assertEqual(rewritten['ChecklistInstanceSlot'], number)
            self.assertEqual(rewritten['CFBundleIdentifier'], f'org.checklist.app.test{number}')
            self.assertEqual(rewritten['CFBundleName'], f'Checklist Test {number}')
            self.assertEqual(rewritten['CFBundleDisplayName'], f'Checklist Test {number}')
            self.assertEqual(rewritten['CFBundleVersion'], '94')
        self.assertNotIn('ChecklistInstanceSlot', original)

    def test_refuses_outside_slot_and_symlinks(self):
        with test_directory() as directory:
            root = Path(directory).resolve() / 'slot-1'; root.mkdir()
            outside = root.parent / 'live'; outside.mkdir()
            self.assertEqual(harness.contained(root / 'data', root), root / 'data')
            for value in [outside, root / '..' / 'live', root.parent / 'slot-10/data']:
                with self.assertRaises(ValueError): harness.contained(value, root)
            (root / 'data').symlink_to(outside)
            with self.assertRaises(ValueError): harness.contained(root / 'data/file', root)

    def test_refuses_symlinked_slot_parent(self):
        with test_directory() as directory:
            base = Path(directory).resolve()
            (base / 'real').mkdir(); (base / 'alias').symlink_to(base / 'real')
            with self.assertRaises(ValueError): harness.contained(base / 'alias/slot-1', base / 'alias')

    def test_relative_snapshot_paths(self):
        for value in ['objects/a', 'icons/a.png', 'source-captures/a/b/source/c', 'staging/attachment-imports/a', 'source-executions/a']:
            self.assertEqual(str(harness.relative_path(value)), value)
        for value in ['/etc/passwd', '../a', 'objects/../../x', 'objects//x', 'objects/./x', 'connections.json', '', 'objects/a\0b']:
            with self.subTest(value=value), self.assertRaises(ValueError): harness.relative_path(value)

    def selected(self):
        return {'build_id': 'build-a', 'source_fingerprint': 'fingerprint-a',
                'checks': {'build_id': 'build-a', 'source_fingerprint': 'fingerprint-a', 'passed': True}}

    def backup(self):
        return dict(self.selected(), seed={'kind': 'backup', 'live_snapshot': True})

    def test_promotion_requires_both_checks(self):
        selected = self.selected()
        self.assertEqual(harness.promotion_gates(selected, [self.backup()]),
                         {'selected_build_check': True, 'live_snapshot_check_same_build': True})
        self.assertFalse(harness.promotion_gates(selected, [selected])['live_snapshot_check_same_build'])
        selected['checks']['passed'] = False
        self.assertFalse(harness.promotion_gates(selected, [self.backup()])['selected_build_check'])

    def test_promotion_refuses_stale_or_foreign_snapshot_evidence(self):
        for field, value in [('build_id', 'old'), ('source_fingerprint', 'old'), ('passed', False)]:
            backup = self.backup(); backup['checks'][field] = value
            self.assertFalse(harness.promotion_gates(self.selected(), [backup])['live_snapshot_check_same_build'])
        for seed in [{'kind': 'slot', 'live_snapshot': True}, {'kind': 'backup', 'live_snapshot': False}]:
            self.assertFalse(harness.promotion_gates(self.selected(), [dict(self.backup(), seed=seed)])['live_snapshot_check_same_build'])

    def test_no_check_is_not_pass(self):
        for checks in [None, {}, {'passed': True}]:
            self.assertFalse(harness.promotion_gates(dict(self.selected(), checks=checks), [])['selected_build_check'])

    def test_live_seed_root_is_never_read(self):
        for source in [harness.LIVE, harness.LIVE / 'objects', harness.LIVE / 'checklist.sqlite']:
            with self.assertRaises(ValueError): harness.snapshot_seed(source, Path('unused'))

    def test_lock_is_per_slot_and_never_removed_on_contention(self):
        with test_directory() as directory, patch.object(harness, 'BASE', Path(directory).resolve()):
            with harness.locked(1):
                with self.assertRaises(ValueError):
                    with harness.locked(1): pass
                with harness.locked(2): self.assertTrue((harness.BASE / '.slot-1.lock').exists())
            self.assertFalse((harness.BASE / '.slot-1.lock').exists())

    def test_metadata_cannot_select_another_slot(self):
        with test_directory() as directory, patch.object(harness, 'BASE', Path(directory).resolve()):
            p = harness.checked(1); p['folder'].mkdir()
            (p['folder'] / 'slot.json').write_text(json.dumps({'slot': 2}))
            with self.assertRaises(ValueError): harness.load(p)

class AdditionalGuardsTests(unittest.TestCase):
    def test_origin_receipts_require_hash_bound_instance_local_executor_capability(self):
        with test_directory() as directory:
            base = Path(directory).resolve()
            names = ['TicketObjectDeletion.swift', 'TicketCleanupPreparation.swift', 'ArchiveCleanupExecutor.swift', 'MediaCleanupTrash.swift']
            inputs = []
            for name in names:
                relative = 'Sources/ChecklistCore/' + name
                file = base / 'source' / relative;file.parent.mkdir(parents=True, exist_ok=True)
                file.write_text('    static let ticketObjectDeletionLocalPathVersion = 2\n' if name == names[0] else 'audited consumer')
                inputs.append({'path': relative, 'sha256': harness.sha(file)})
            manifest = {'inputs': inputs};counts = {'receipt_origin_absolute': 1}
            harness.require_receipt_path_support(base, manifest, counts)
            harness.require_receipt_path_support(base, manifest, {'receipt_unavailable_absolute': 1})
            harness.require_receipt_path_support(base, manifest, {'receipt_nonlocal_trash_absolute': 1})
            with self.assertRaisesRegex(ValueError, 'predates'):
                harness.require_receipt_path_support(base, {'inputs': []}, {'receipt_unavailable_absolute': 1})
            harness.require_receipt_path_support(base, {'inputs': []}, {})
            for index in range(len(inputs)):
                with self.subTest(missing=names[index]), self.assertRaisesRegex(ValueError, 'predates'):
                    harness.require_receipt_path_support(base, {'inputs': inputs[:index] + inputs[index + 1:]}, counts)
                file = base / 'source' / inputs[index]['path'];original = file.read_text();file.write_text('changed')
                with self.subTest(changed=names[index]), self.assertRaisesRegex(ValueError, 'no verified'):
                    harness.require_receipt_path_support(base, manifest, counts)
                file.write_text(original)
            file = base / 'source' / inputs[0]['path'];file.write_text('old executor')
            inputs[0]['sha256'] = harness.sha(file)
            with self.assertRaisesRegex(ValueError, 'predates'):
                harness.require_receipt_path_support(base, manifest, counts)
            file.write_text('    static let ticketObjectDeletionLocalPathVersion = 1\n')
            inputs[0]['sha256'] = harness.sha(file)
            with self.assertRaisesRegex(ValueError, 'predates'):
                harness.require_receipt_path_support(base, manifest, {'receipt_nonlocal_trash_absolute': 1})

    def test_origin_receipt_cannot_start_an_old_stage_before_launch(self):
        with test_directory() as directory, patch.object(harness, 'BASE', Path(directory).resolve() / 'slots'):
            p = harness.paths(2)
            p['data'].mkdir(parents=True)
            store_fixture(p['data'] / 'checklist.sqlite', 2)
            metadata = {'seed': {'kind': 'backup', 'source_root': '/owned/source'}, 'mode': 'stopped', 'stage_path': '/unused-stage'}
            with patch.object(harness, 'load', return_value=metadata), \
                 patch.object(harness, 'bundle_check', return_value={'inputs': [{'path': harness.SLOT_START_SOURCE}]}), \
                 patch.object(harness, 'require_managed_path_support', return_value=5), \
                 patch.object(harness, 'launch_state', return_value={'registered': False}), \
                 patch.object(harness, 'require_local_paths', return_value={'receipt_origin_absolute': 1}), \
                 patch.object(harness, 'run') as run:
                with self.assertRaisesRegex(ValueError, 'predates instance-local deletion receipts'):
                    harness.start(SimpleNamespace(slot=2, gui=False), p)
                run.assert_not_called()

    def test_old_stages_cannot_produce_test_bundles(self):
        with self.assertRaises(ValueError): harness.require_instance_support({'inputs': []})
        harness.require_instance_support({'inputs': [{'path': 'Sources/ChecklistIPC/ChecklistInstance.swift'}]})

    def test_stage_schema_comes_from_the_verified_captured_migrations(self):
        with test_directory() as directory:
            capture = Path(directory).resolve()
            migration = capture / 'source' / harness.SCHEMA_SOURCE
            paths = capture / 'source/Sources/ChecklistCore/ManagedPaths.swift'
            migration.parent.mkdir(parents=True);paths.write_text('managed paths')
            def stage(text):
                migration.write_text(text)
                return {'inputs': [{'path': harness.SCHEMA_SOURCE, 'sha256': harness.sha(migration)},
                                   {'path': 'Sources/ChecklistCore/ManagedPaths.swift', 'sha256': harness.sha(paths)}]}
            schema_four = ('static var managedPathsLedger: JSON\n    static let currentSchema = 4\n'
                           '"PRAGMA user_version=1"\n"PRAGMA user_version=4"\n"PRAGMA user_version=3"\n')
            self.assertEqual(harness.require_managed_path_support(capture, stage(schema_four)), 4)
            # A schema-3 stage predates the constant; its highest migration target names it.
            self.assertEqual(harness.require_managed_path_support(capture, stage('managedPathsLedger "PRAGMA user_version=2" "PRAGMA user_version=3"')), 3)
            for text in ['managedPathsLedger "PRAGMA user_version=2"', '"PRAGMA user_version=3"',
                         'managedPathsLedger\n    static let currentSchema = 5\n"PRAGMA user_version=4"']:
                with self.subTest(text=text), self.assertRaises(ValueError):
                    harness.require_managed_path_support(capture, stage(text))
            manifest = stage(schema_four);migration.write_text(schema_four + '// changed')
            with self.assertRaisesRegex(ValueError, 'no verified schema-3'):
                harness.require_managed_path_support(capture, manifest)

    def test_dry_run_never_acquires_a_lock(self):
        with patch.object(sys, 'argv', ['test_instances.py', 'promote', '--slot', '1', '--dry-run']), \
             patch.object(harness, 'promote') as promote, patch.object(harness, 'locked') as locked:
            harness.main()
            promote.assert_called_once()
            locked.assert_not_called()

    def test_stop_refuses_a_foreign_service_pid(self):
        p = harness.paths(1)
        with patch.object(harness, 'processes', return_value={'app': [], 'service': [], 'cli': []}), \
             patch.object(harness, 'launch_state', return_value={'registered': True, 'pid': 5923}), \
             patch.object(harness, 'process_path', return_value='/Applications/Checklist.app/Contents/MacOS/ChecklistApp'), \
             patch.object(harness, 'run') as run:
            with self.assertRaises(ValueError): harness.stop(p)
            run.assert_not_called()

    def test_launchd_program_cannot_point_to_live_app(self):
        p = harness.paths(1)
        result = subprocess.CompletedProcess([], 0, stdout=' state = waiting\n program = /Applications/Checklist.app/Contents/MacOS/ChecklistService\n', stderr='')
        with patch.object(harness, 'run', return_value=result):
            with self.assertRaises(ValueError): harness.launch_state(p)

    def test_slot_seed_refuses_an_aliased_data_root(self):
        with test_directory() as directory, patch.object(harness, 'BASE', Path(directory).resolve()):
            other = harness.checked(2); other['folder'].mkdir()
            outside = harness.BASE / 'outside'; outside.mkdir()
            other['data'].symlink_to(outside)
            harness.save(other, {'slot': 2, 'build_id': 'fixture'})
            with patch.object(harness, 'stopped'):
                with self.assertRaises(ValueError): harness.slot_seed(other, harness.BASE / 'destination')

    def test_slot_seed_copies_bytes_and_excludes_connections(self):
        with test_directory() as directory, patch.object(harness, 'BASE', Path(directory).resolve()):
            other = harness.checked(2); other['data'].mkdir(parents=True)
            (other['data'] / 'connections.json').write_text('credential-reference')
            # CL-374: the slot seed never copies agent credential files.
            (other['data'] / 'OwnerPrivate').mkdir()
            (other['data'] / 'OwnerPrivate' / 'installation_credential-synthetic.json').write_text('credential')
            store_fixture(other['data'] / 'checklist.sqlite', schema=2)
            harness.save(other, {'slot': 2, 'build_id': 'fixture'})
            destination = harness.BASE / 'destination'; destination.mkdir()
            with patch.object(harness, 'stopped'):
                seed = harness.slot_seed(other, destination)
            self.assertEqual(harness.sha(destination / 'checklist.sqlite'), harness.sha(other['data'] / 'checklist.sqlite'))
            self.assertFalse((destination / 'connections.json').exists())
            self.assertFalse((destination / 'OwnerPrivate').exists())
            self.assertEqual(list(destination.rglob('installation_credential-*')), [])
            self.assertEqual(seed['source_build_id'], 'fixture')

    def test_log_alias_is_refused_before_bootstrap(self):
        from types import SimpleNamespace
        with test_directory() as directory, patch.object(harness, 'BASE', Path(directory).resolve()):
            p = harness.checked(1); (p['folder'] / 'logs').mkdir(parents=True)
            (p['folder'] / 'logs/service.stdout.log').symlink_to(harness.BASE / 'outside')
            with patch.object(harness, 'load', return_value={'seed': {'kind': 'empty'}, 'mode': 'stopped'}), patch.object(harness, 'bundle_check'), patch.object(harness, 'run') as run:
                with self.assertRaises(ValueError): harness.start(SimpleNamespace(gui=False, slot=1), p)
                run.assert_not_called()


class StopWaitTests(unittest.TestCase):
    @contextmanager
    def stopping(self, launches, observations):
        with test_directory() as directory, ExitStack() as stack:
            stack.enter_context(patch.object(harness, 'BASE', Path(directory).resolve()))
            p = harness.paths(4); p['folder'].mkdir()
            (p['folder'] / 'slot.json').write_text(json.dumps({'slot': 4, 'mode': 'headless'}))
            state = SimpleNamespace(p=p, elapsed=0.0)
            def sleep(seconds):
                self.assertGreater(seconds, 0); self.assertLessEqual(seconds, .1)
                state.elapsed += seconds
            state.launch = stack.enter_context(patch.object(harness, 'launch_state', side_effect=launches))
            state.processes = stack.enter_context(patch.object(harness, 'processes', side_effect=observations))
            state.path = stack.enter_context(patch.object(harness, 'process_path', return_value=''))
            state.kill = stack.enter_context(patch.object(harness.os, 'kill'))
            state.run = stack.enter_context(patch.object(harness, 'run'))
            state.load = stack.enter_context(patch.object(harness, 'load', return_value={'slot': 4, 'mode': 'headless'}))
            state.save = stack.enter_context(patch.object(harness, 'save'))
            state.sleep = stack.enter_context(patch.object(harness.time, 'sleep', side_effect=sleep))
            stack.enter_context(patch.object(harness.time, 'monotonic', side_effect=lambda: state.elapsed))
            yield state

    def test_stop_waits_for_asynchronous_launchd_removal(self):
        empty = {'app': [], 'service': [], 'cli': []}
        registered = {'registered': True, 'state': 'removing', 'pid': None}
        absent = {'registered': False, 'state': 'absent', 'pid': None}
        with self.stopping([registered] * 4 + [absent], [empty] * 5) as state:
            harness.stop(state.p)
            self.assertEqual(state.sleep.call_count, 3)
            state.run.assert_called_once_with(['launchctl', 'bootout', f'gui/{os.getuid()}/{state.p["label"]}'])
            state.kill.assert_not_called(); state.path.assert_not_called()
            self.assertEqual(state.save.call_args.args[1]['mode'], 'stopped')

    def test_stop_waits_for_exiting_cli_without_signaling_it(self):
        cli = {'app': [], 'service': [], 'cli': [7493]}
        empty = {'app': [], 'service': [], 'cli': []}
        absent = {'registered': False, 'state': 'absent', 'pid': None}
        with self.stopping(itertools.repeat(absent), [cli, cli, cli, empty]) as state:
            harness.stop(state.p)
            self.assertEqual(state.sleep.call_count, 2)
            state.kill.assert_not_called(); state.path.assert_not_called(); state.run.assert_not_called()
            self.assertEqual(state.save.call_args.args[1]['mode'], 'stopped')

    def test_stop_timeout_reports_remaining_pids_and_launchd_without_marking_stopped(self):
        before = {'app': [7451], 'service': [7452], 'cli': [7453]}
        remaining = {'app': [], 'service': [7452], 'cli': [7453]}
        registered = {'registered': True, 'state': 'removing', 'pid': 7452}
        observations = itertools.chain([before], itertools.repeat(remaining))
        with self.stopping(itertools.repeat(registered), observations) as state:
            state.path.side_effect = lambda pid: str(state.p['bundle'] / 'Contents/MacOS' /
                                                    {7451: 'ChecklistApp', 7452: 'ChecklistService'}[pid])
            with self.assertRaises(ValueError) as failure: harness.stop(state.p)
            message = str(failure.exception)
            self.assertIn('Slot still has a running process; preserve it for reconciliation.', message)
            for value in ['7452', '7453', 'removing', 'registered']: self.assertIn(value, message)
            self.assertAlmostEqual(state.elapsed, 10)
            state.kill.assert_called_once_with(7451, harness.signal.SIGTERM)
            state.run.assert_called_once_with(['launchctl', 'bootout', f'gui/{os.getuid()}/{state.p["label"]}'])
            state.load.assert_not_called(); state.save.assert_not_called()
            self.assertEqual(json.loads((state.p['folder'] / 'slot.json').read_text())['mode'], 'headless')


class DestroyCleanupTests(unittest.TestCase):
    def setUp(self):
        identity = patch.dict(os.environ, {'CODEX_THREAD_ID': '', 'CLAUDE_SESSION_ID': '', 'CLAUDE_CODE_SESSION_ID': '', 'CHECKLIST_SESSION_ID': ''})
        identity.start()
        self.addCleanup(identity.stop)

    @contextmanager
    def slot(self, number=4, populated=True, *, unused_only=False, home_leaf=None):
        import clean_scratch

        with test_directory() as directory, ExitStack() as stack:
            home = Path(directory).resolve()
            if home_leaf is not None:
                home /= home_leaf
                home.mkdir()
            stack.enter_context(patch.object(harness.Path, 'home', return_value=home))
            stack.enter_context(patch.dict(os.environ, CHECKLIST_TRASH_DIR=str(home / '.Trash')))
            stack.enter_context(patch.object(harness, 'BASE', home / 'slots'))
            p = harness.paths(number)
            p['folder'].mkdir(parents=True)
            (p['folder'] / 'slot.json').write_text(json.dumps({'slot': number}))
            preferences = home / 'Library/Preferences'; preferences.mkdir(parents=True)
            workspace = f'Checklist.Test{number}.Workspace.00000000-0000-4000-8000-00000000000A'
            domains = [p['identifier'], workspace]
            other = number % 4 + 1
            preserved = ['org.checklist.app', f'org.checklist.app.test{other}',
                         'Checklist.Workspace.00000000-0000-4000-8000-000000000004',
                         f'Checklist.Test{other}.Workspace.00000000-0000-4000-8000-000000000004',
                         f'Checklist.Test{number}0.Workspace.00000000-0000-4000-8000-000000000004',
                         f'Checklist.Test{number}.Workspace.not-a-uuid', workspace + '.extra']
            for domain in preserved + (domains if populated else []):
                (preferences / (domain + '.plist')).write_text('fixture')
            saved_root = home / 'Library/Saved Application State'; saved_root.mkdir()
            saved = saved_root / (p['identifier'] + '.savedState')
            preserved_state = [saved_root / (domain + '.savedState') for domain in preserved[:2]]
            for folder in preserved_state + ([saved] if populated else []): folder.mkdir()
            calls = []
            stopped = stack.enter_context(patch.object(harness, 'stop'))
            stack.enter_context(patch.object(harness, 'stopped'))
            stack.enter_context(patch.object(clean_scratch, 'running_paths', return_value=[]))
            def run(command, **kwargs):
                self.assertEqual(stopped.call_count, 0 if unused_only else 1,
                                 'explicit cleanup must follow stop; idle cleanup must never stop')
                command = [str(value) for value in command]; calls.append(command)
                if command[0] == 'security': raise AssertionError('destroy must never run security: ' + str(command))
                self.assertEqual(command[:2], ['defaults', 'delete'])
                self.assertEqual(len(command), 3); self.assertIn(command[2], domains)
                file = preferences / (command[2] + '.plist')
                code = 0 if file.exists() else 1
                file.unlink(missing_ok=True)
                return SimpleNamespace(returncode=code, stdout='',
                                       stderr=f'Domain ({command[2]}) not found.' if code else '')
            stack.enter_context(patch.object(harness, 'run', side_effect=run))
            output = stack.enter_context(redirect_stdout(io.StringIO()))
            yield SimpleNamespace(p=p, home=home, preferences=preferences, domains=domains,
                                  preserved=preserved, saved=saved, preserved_state=preserved_state,
                                  calls=calls, output=output, stopped=stopped)

    def test_destroy_cleans_only_the_exact_slot_names_after_stop(self):
        for number in range(1, 5):
            with self.subTest(slot=number), self.slot(number) as state:
                receipt = harness.destroy(state.p)
                self.assertTrue(all(not (state.preferences / (domain + '.plist')).exists()
                                    for domain in state.domains))
                self.assertTrue(all((state.preferences / (domain + '.plist')).read_text() == 'fixture'
                                    for domain in state.preserved))
                self.assertTrue(all(folder.is_dir() for folder in state.preserved_state))
                self.assertFalse(state.saved.exists()); self.assertFalse(state.p['folder'].exists())
                trashed = list((state.home / '.Trash').iterdir())
                self.assertEqual(len(trashed), 2)
                self.assertTrue(any(path.name.startswith(state.saved.name + '-Checklist-') for path in trashed))
                self.assertIn('ignored', receipt['keychain'])
                self.assertNotIn('keychain_items_removed', receipt)
                self.assertEqual(receipt['preference_domains_removed'], sorted(state.domains))
                self.assertEqual(receipt['preference_domains_removed_count'], 2)
                self.assertEqual(receipt['trashed_count'], 2)
                self.assertIn('Destroy receipt:', state.output.getvalue())
                self.assertEqual(sorted(state.calls), [['defaults', 'delete', domain] for domain in sorted(state.domains)])

    def test_destroy_receipts_count_slot_and_saved_state_only_while_in_trash(self):
        from clean_scratch import trash_move_ledger_path, trash_usage

        with self.slot(populated=False, home_leaf='home\nfixture') as state:
            trash = state.home / '.Trash'
            restored = state.home / 'restored'
            restored.mkdir()
            state.saved.mkdir()
            sources = [
                (state.saved, 'window-state', os.urandom(19_000)),
                (state.p['folder'], 'work.txt', os.urandom(130_000)),
            ]
            for folder, name, data in sources:
                (folder / name).write_bytes(data)

            receipt = harness.destroy(state.p)
            self.assertEqual(receipt['trashed_count'], 2)
            self.assertEqual(receipt['trashed'], [str(folder) for folder, _, _ in sources])
            self.assertEqual([move['source'] for move in receipt['moves']], receipt['trashed'])
            for move in receipt['moves']:
                self.assertGreater(move['final_gate_ms'], 0)
                self.assertGreater(move['residual_window_ms'], 0)
                self.assertLessEqual(move['residual_window_ms'], move['final_gate_ms'])
            self.assertFalse(state.p['folder'].exists())
            self.assertFalse(state.saved.exists())
            destinations = sorted(trash.iterdir())
            self.assertEqual(len(destinations), 2)
            expected_moves = set()
            for folder, name, data in sources:
                destination, = [entry for entry in destinations
                                if entry.name.startswith(folder.name + '-Checklist-')]
                self.assertEqual((destination / name).read_bytes(), data)
                expected_moves.add((str(folder), str(destination)))
            rows = [json.loads(line) for line in trash_move_ledger_path().read_text().splitlines() if line.strip()]
            intents = {row['id']: row['source'] for row in rows
                       if row['state'] == 'intent' and row['route'] == 'slot'}
            self.assertEqual({(intents[row['id']], row['destination']) for row in rows
                              if row['state'] == 'moved' and row['id'] in intents}, expected_moves)
            self.assertEqual({(move['source'], move['trash']) for move in receipt['moves']}, expected_moves)
            self.assertEqual({row['destination']: row['final_gate_ms'] for row in rows if row['state'] == 'moved'},
                             {move['trash']: move['final_gate_ms'] for move in receipt['moves']})

            def allocated(path):
                size = subprocess.check_output(['/usr/bin/du', '-sk', str(path)], text=True).split()[0]
                return int(size) * 1024

            sizes = [allocated(destination) for destination in destinations]
            self.assertGreater(min(sizes), 0)
            self.assertEqual(trash_usage()['trash_bytes'], sum(sizes))
            destinations[0].rename(restored / destinations[0].name)
            self.assertEqual(trash_usage()['trash_bytes'], sizes[1])
            destinations[1].rename(restored / destinations[1].name)
            self.assertEqual(trash_usage()['trash_bytes'], 0)

    def test_destroy_final_gate_retains_replacement_and_new_nested_entry(self):
        import retire_old_bundles as bundles

        cases = itertools.product([False, True], ['slot', 'saved state'], ['replacement', 'new child'])
        for unused_only, kind, change in cases:
            with (self.subTest(unused_only=unused_only, source=kind, change=change),
                  self.slot(populated=False, unused_only=unused_only) as state):
                candidate = state.p['folder'] if kind == 'slot' else state.saved
                candidate.mkdir(exist_ok=True)
                nested = candidate / 'nested'
                nested.mkdir()
                (nested / 'old-payload').write_text('original')
                replacement = state.home / 'replacement'
                replacement.mkdir()
                (replacement / 'slot.json').write_text(json.dumps({'slot': 4}))
                (replacement / '.checklist-workspace.json').write_text(
                    json.dumps({'session_id': 'fixture-owner', 'released': False}))
                (replacement / 'protected-payload').write_text('unique protected work')
                parked = state.home / 'parked-original'
                protected_payload = (candidate / 'protected-payload' if change == 'replacement'
                                     else nested / 'protected-payload')
                expected_inode = (replacement if change == 'replacement' else candidate).stat().st_ino
                append = bundles.append_trash_move_ledger
                injections = []

                def publish_intent(rows):
                    records = list(rows)
                    append(records)
                    if any(row['state'] == 'intent' and row['source'] == str(candidate) for row in records):
                        if change == 'replacement':
                            candidate.rename(parked)
                            replacement.rename(candidate)
                        else:
                            protected_payload.write_text('unique protected work')
                        injections.append(candidate.stat().st_ino)

                refusal = None
                with patch.object(bundles, 'append_trash_move_ledger', side_effect=publish_intent):
                    try:
                        harness.destroy(state.p, unused_only=unused_only)
                    except (OSError, ValueError) as error:
                        refusal = error

                self.assertEqual(injections, [expected_inode])
                trashed = list((state.home / '.Trash').iterdir())
                self.assertTrue(protected_payload.is_file(),
                                {'trash': [str(path) for path in trashed], 'error': str(refusal)})
                self.assertEqual(protected_payload.read_text(), 'unique protected work')
                self.assertEqual(candidate.stat().st_ino, expected_inode)
                if change == 'replacement':
                    self.assertEqual((parked / 'nested/old-payload').read_text(), 'original')
                self.assertEqual(trashed, [])
                self.assertIsNotNone(refusal)
                self.assertIn('retain', str(refusal).lower())

    def test_destroy_final_process_gate_restores_slot_used_by_identity(self):
        import clean_scratch
        import retire_old_bundles as bundles

        with self.slot(populated=False, unused_only=True) as state:
            folder = state.p['folder']
            payload = folder / 'open\nfile'
            payload.write_text('newly opened')
            metadata = payload.stat()
            append = bundles.append_trash_move_ledger
            intents = []

            def publish_intent(rows):
                records = list(rows)
                append(records)
                intents.extend(row for row in records if row['state'] == 'intent'
                               and row['source'] == str(folder))

            def process_reader():
                if not intents:
                    return []
                intent, = intents
                staged = Path(intent['staged'])
                self.assertFalse(folder.exists())
                self.assertEqual((staged / payload.name).stat().st_ino, metadata.st_ino)
                return clean_scratch.ProcessSnapshot([], [(metadata.st_dev, metadata.st_ino)])

            with (patch.object(bundles, 'append_trash_move_ledger', side_effect=publish_intent),
                  patch.object(clean_scratch, 'running_paths', side_effect=process_reader)):
                with self.assertRaisesRegex(ValueError, 'running app or check'):
                    harness.destroy(state.p, unused_only=True)
            self.assertEqual(payload.stat().st_ino, metadata.st_ino)
            self.assertEqual(payload.read_text(), 'newly opened')
            self.assertEqual(list((state.home / '.Trash').iterdir()), [])
            intent, = intents
            self.assertFalse(Path(intent['staged']).exists())
            ledger = clean_scratch.trash_move_ledger_path()
            rows = list(map(json.loads, filter(str.strip, ledger.read_text().splitlines())))
            self.assertEqual([row['state'] for row in rows if row.get('id') == intent['id']],
                             ['intent', 'retained'])

    def test_destroy_retains_a_nested_entry_added_during_staged_process_preflight(self):
        import clean_scratch
        from retire_old_bundles import is_trash_stage

        with self.slot(populated=False, unused_only=True) as state:
            folder = state.p['folder']
            (folder / 'nested').mkdir()

            def process_reader():
                for sibling in folder.parent.iterdir():
                    if is_trash_stage(sibling):
                        (sibling / 'nested/late work').write_text('unique')
                return []

            with patch.object(clean_scratch, 'running_paths', side_effect=process_reader):
                with self.assertRaisesRegex(ValueError, 'changed during staging or final protection checks'):
                    harness.destroy(state.p, unused_only=True)
            self.assertEqual((folder / 'nested/late work').read_text(), 'unique')
            self.assertFalse(list((state.home / '.Trash').iterdir()))

    def test_destroy_saved_state_rechecks_associated_slot_for_entries_and_final_process_use(self):
        import clean_scratch
        from retire_old_bundles import is_trash_stage

        for unused_only, cause in itertools.product((False, True), ('open inode', 'changed entry')):
            with (self.subTest(unused_only=unused_only, cause=cause),
                  self.slot(populated=False, unused_only=unused_only) as state,
                  ExitStack() as descriptors):
                state.saved.mkdir()
                (state.saved / 'window-state').write_text('keep the state')
                nested = state.p['folder'] / 'nested'
                nested.mkdir()
                payload = nested / 'held\nfile'
                payload.write_text('original')
                samples = []
                observed_identity = []

                def process_reader():
                    if not any(is_trash_stage(path) for path in state.saved.parent.iterdir()):
                        return []
                    samples.append(cause)
                    if cause == 'changed entry' and len(samples) == 1:
                        (nested / 'late work').write_text('preserve this new entry')
                    if cause == 'open inode' and len(samples) == 2:
                        descriptor = os.open(payload, os.O_RDONLY)
                        descriptors.callback(os.close, descriptor)
                        info = os.fstat(descriptor)
                        observed_identity.append((info.st_dev, info.st_ino))
                        return clean_scratch.ProcessSnapshot((), observed_identity)
                    return []

                with patch.object(clean_scratch, 'running_paths', side_effect=process_reader):
                    try:
                        receipt = harness.destroy(state.p, unused_only=unused_only)
                    except (OSError, ValueError) as error:
                        refusal = str(error)
                        receipt = None
                    else:
                        refusal = None

                self.assertTrue(samples)
                self.assertEqual(list((state.home / '.Trash').glob('*')), [], receipt or refusal)
                self.assertEqual((state.saved / 'window-state').read_text(), 'keep the state')
                self.assertEqual(payload.read_text(), 'original')
                if cause == 'open inode':
                    self.assertEqual(len(observed_identity), 1)
                    self.assertIn('running app or check', refusal)
                else:
                    self.assertEqual((nested / 'late work').read_text(), 'preserve this new entry')
                    self.assertIn('slot entries changed', refusal.lower())

    def test_destroy_retains_recorded_stage_after_relocation(self):
        import clean_scratch
        from retire_old_bundles import TrashReceiptBatch

        cases = itertools.product((False, True), ('slot', 'saved state'),
                                  ('standalone', 'scratch'), ('nested', 'candidate root'))
        for unused_only, kind, journal, relocation in cases:
            with (self.subTest(unused_only=unused_only, source=kind, journal=journal,
                               relocation=relocation),
                  self.slot(populated=False, unused_only=unused_only) as state):
                folder = state.p['folder'] if kind == 'slot' else state.saved
                folder.mkdir(exist_ok=True)
                if relocation == 'candidate root':
                    source = state.home / 'original-location' / 'previous'
                    source.mkdir(parents=True)
                    if kind == 'slot':
                        (folder / 'slot.json').rename(source / 'slot.json')
                    folder.rename(state.home / 'old-fixture-folder')
                else:
                    source = folder / 'original-parent' / 'previous'
                    source.mkdir(parents=True)
                (source / 'work').write_text('only copy of retained work')
                if journal == 'scratch':
                    clean_scratch.stage_records_path().parent.mkdir(parents=True)
                    staged = clean_scratch.ScratchTrash().stage(source)
                else:
                    with TrashReceiptBatch('build', [source]) as ledger:
                        staged = ledger.stage(source)
                recorded = staged.stat()
                if relocation == 'candidate root':
                    moved = staged.rename(folder)
                else:
                    parent = staged.parent.rename(staged.parent.with_name('new-parent'))
                    moved = (parent / staged.name).rename(parent / 'recovered-work')
                self.assertTrue(os.path.samestat(moved.stat(), recorded))
                before = moved.relative_to(folder)

                try:
                    receipt = harness.destroy(state.p, unused_only=unused_only)
                except (OSError, ValueError) as error:
                    refusal = str(error)
                else:
                    refusal = None
                    for move in receipt['moves']:
                        if move['source'] == str(folder):
                            removed = Path(move['trash']) / before
                            self.assertTrue(os.path.samestat(removed.stat(), recorded))
                            self.assertEqual((removed / 'work').read_text(), 'only copy of retained work')

                self.assertEqual(list((state.home / '.Trash').glob('*')), [], state.output.getvalue())
                self.assertIsNotNone(refusal)
                self.assertIn('recovery', refusal)
                self.assertTrue(os.path.samestat(moved.stat(), recorded))
                self.assertEqual((moved / 'work').read_text(), 'only copy of retained work')

    def test_destroy_shared_gate_retention_matrix(self):
        import clean_scratch
        from retire_old_bundles import TrashReceiptBatch

        protections = ('replacement', 'new entry', 'reappeared name', 'open file', 'cwd', 'registered job',
                       'slot lock', 'recorded stage', 'recorded scratch stage', 'uncommitted Git work')
        idle_protections = ('held marker', 'assigned slot', 'bound tickets')
        for unused_only, kind in itertools.product((False, True), ('slot', 'saved state')):
            for protection in protections + (idle_protections if unused_only else ()):
                with (self.subTest(unused_only=unused_only, source=kind, protection=protection),
                      self.slot(populated=False, unused_only=unused_only) as state,
                      ExitStack() as descriptors):
                    folder = state.p['folder'] if kind == 'slot' else state.saved
                    folder.mkdir(exist_ok=True)
                    nested = folder / 'nested'
                    nested.mkdir()
                    payload = nested / 'original work'
                    payload.write_text('original')
                    original_inode = folder.stat().st_ino
                    parked = state.home / 'parked-stage'
                    staged_paths = []
                    open_files = []
                    observe_use = []
                    prepare = TrashReceiptBatch.stage

                    if protection in {'recorded stage', 'recorded scratch stage'}:
                        child = folder / 'obsolete'
                        child.mkdir()
                        (child / 'unsettled work').write_text('recovery needed')
                        if protection == 'recorded stage':
                            with TrashReceiptBatch('build', [child]) as ledger:
                                recovery = ledger.stage(child)
                        else:
                            clean_scratch.stage_records_path().parent.mkdir(parents=True)
                            recovery = clean_scratch.ScratchTrash().stage(child)
                    if protection == 'uncommitted Git work':
                        subprocess.run(['git', '-C', str(nested), 'init', '-q'],
                                       check=True, capture_output=True, timeout=10)
                    if protection == 'bound tickets':
                        (nested / clean_scratch.WORKSPACE_MARKER).write_text(json.dumps({
                            'version': 1, 'session_id': 'fixture-owner', 'purpose': 'ticket-bound slot',
                            'released': True, 'tickets': ['CL-537'],
                            'workspace_identity': clean_scratch.workspace_identity(nested),
                            'ticket_binding': {
                                'project_id': '00000000-0000-4000-8000-000000000001',
                                'tickets': {'CL-537': '00000000-0000-4000-8000-000000000002'},
                            },
                        }))

                    def stage(ledger, source):
                        staged = prepare(ledger, source)
                        if source != folder:
                            return staged
                        staged_paths.append(staged)
                        if protection == 'replacement':
                            staged.rename(parked)
                            staged.mkdir()
                            (staged / 'replacement work').write_text('unrelated')
                        elif protection == 'new entry':
                            (staged / 'nested/late work').write_text('unique')
                        elif protection == 'reappeared name':
                            folder.mkdir()
                            (folder / 'new work').write_text('unique')
                        elif protection == 'held marker':
                            clean_scratch.write_marker(staged / 'nested', 'fixture-owner', 'hold the slot')
                        elif protection == 'slot lock':
                            lock = state.p['folder'].parent / '.slot-4.lock'
                            lock.mkdir()
                        elif protection in {'open file', 'cwd'}:
                            path = staged / payload.relative_to(folder) if protection == 'open file' else staged / 'nested'
                            fd = os.open(path, os.O_RDONLY)
                            descriptors.callback(os.close, fd)
                            open_files.append(fd)
                        return staged

                    def read_processes():
                        if not open_files:
                            return []
                        info = os.fstat(open_files[-1])
                        observe_use.append((info.st_dev, info.st_ino))
                        return clean_scratch.ProcessSnapshot((), observe_use[-1:])

                    def stopped(_slot):
                        if staged_paths and protection == 'registered job':
                            raise ValueError('Staged slot is still registered.')

                    # Saved-state retirement checks the logical slot, which has not
                    # yet moved. Make any new assignment visible at that boundary.
                    def verify_idle_assignment(staged=None, entries=None):
                        if protection == 'assigned slot' and (staged is not None or
                                                              kind == 'saved state' and staged_paths):
                            raise ValueError('Keep this assigned slot.')

                    receipt = None
                    refusal = None
                    with (patch.object(TrashReceiptBatch, 'stage', stage),
                          patch.object(clean_scratch, 'running_paths', side_effect=read_processes),
                          patch.object(harness, 'stopped', side_effect=stopped)):
                        try:
                            receipt = harness.destroy(state.p, unused_only=unused_only,
                                                      verify_idle_protection=verify_idle_assignment)
                        except (OSError, ValueError) as error:
                            refusal = error

                    trashed = list((state.home / '.Trash').glob('*'))
                    self.assertFalse(trashed, receipt)
                    self.assertIsNotNone(refusal)
                    roots = [folder, parked, *staged_paths]
                    original, = [path for path in roots if path.is_dir() and path.stat().st_ino == original_inode]
                    self.assertEqual((original / payload.relative_to(folder)).read_text(), 'original')
                    if protection in {'open file', 'cwd'}:
                        self.assertTrue(observe_use)
                    if protection in {'recorded stage', 'recorded scratch stage'}:
                        self.assertIn('interrupt', str(refusal))
                        self.assertEqual((original / recovery.name / 'unsettled work').read_text(),
                                         'recovery needed')
                    if protection == 'uncommitted Git work':
                        self.assertIn('Git work', str(refusal))
                    if protection == 'slot lock':
                        self.assertIn('Slot command lock changed', str(refusal))
                    if protection == 'bound tickets':
                        self.assertIn('current ticket status unavailable', str(refusal))

    def test_replace_cleans_exact_slot_names_before_copying_stage(self):
        identities = [('explicit', {}, 'slot-fixture'),
                      ('codex', {'CODEX_THREAD_ID': 'slot-fixture'}, None),
                      ('claude', {'CLAUDE_SESSION_ID': 'slot-fixture'}, None),
                      ('checklist', {'CHECKLIST_SESSION_ID': 'slot-fixture'}, None)]
        for number, (identity, environment, session_id) in itertools.product(range(1, 5), identities):
            with self.subTest(slot=number, identity=identity), self.slot(number) as state, \
                 patch.dict(os.environ, environment), redirect_stderr(io.StringIO()) as warnings:
                capture = state.home / 'stage'
                manifest = {'build_id': 'replacement', 'source_fingerprint': 'b' * 64,
                            'signing_profile': {}}
                cleanup_run = harness.run
                def run(command, **kwargs):
                    if command[0] == 'defaults':
                        return cleanup_run(command, **kwargs)
                    if command[0] == 'ditto':
                        marker_path = state.p['folder'] / '.checklist-workspace.json'
                        marker = json.loads(marker_path.read_text())
                        self.assertEqual(marker['session_id'], 'slot-fixture')
                        self.assertEqual(marker['tickets'], ['CL-359'])
                        self.assertFalse(marker['released'])
                        self.assertEqual(marker['source_fingerprint'], 'b' * 64)
                        self.assertTrue(all(not (state.preferences / (domain + '.plist')).exists()
                                            for domain in state.domains))
                        self.assertFalse(state.saved.exists())
                        self.assertTrue(all((state.preferences / (domain + '.plist')).read_text() == 'fixture'
                                            for domain in state.preserved))
                        self.assertTrue(all(folder.is_dir() for folder in state.preserved_state))
                        receipt = json.loads(state.output.getvalue().split('Destroy receipt: ')[1].splitlines()[0])
                        moves = receipt.pop('moves')
                        self.assertEqual(receipt, {
                            'slot': number, 'keychain': 'not touched; a leftover item of an older slot is ignored',
                            'preference_domains_removed': sorted(state.domains),
                            'preference_domains_missing': [], 'preference_domains_removed_count': 2,
                            'trashed': [str(state.saved), str(state.p['folder'])], 'trashed_count': 2})
                        self.assertEqual([move['source'] for move in moves], receipt['trashed'])
                        self.assertTrue(all(move['final_gate_ms'] > 0 for move in moves))
                        info = state.p['bundle'] / 'Contents/Info.plist'
                        info.parent.mkdir(parents=True)
                        info.write_bytes(plistlib.dumps({'CFBundleIdentifier': 'org.checklist.app'}))
                    else:
                        self.assertEqual(command[0], 'codesign')
                    return SimpleNamespace(returncode=0, stdout='', stderr='')
                with patch.object(harness, 'stopped'), \
                     patch.object(harness, 'stage_selection', return_value=(capture, manifest)), \
                     patch.object(harness, 'sign_identity', return_value='-'), \
                     patch.object(harness, 'signing_teams'), patch.object(harness, 'run', side_effect=run):
                    harness.create(SimpleNamespace(slot=number, replace=True, seed='empty', session_id=session_id), state.p)
                self.assertEqual(harness.load(state.p)['build_id'], 'replacement')
                self.assertEqual(len(list((state.home / '.Trash').iterdir())), 2)

    def test_missing_identity_refuses_create_and_replace_before_any_side_effect(self):
        for number, replace, seed in itertools.product(range(1, 5), [False, True],
                                                     ['empty', 'backup:/owned/store', 'slot:2']):
            with self.subTest(slot=number, replace=replace, seed=seed), self.slot(number) as state:
                if not replace:
                    # Exercise a new destination without running the actual destroy path.
                    (state.p['folder'] / 'slot.json').unlink()
                    state.p['folder'].rmdir()
                before = sorted(str(p.relative_to(state.home)) for p in state.home.rglob('*'))
                with patch.object(harness, 'stopped') as stopped, \
                     patch.object(harness, 'stage_selection') as stage, \
                     patch.object(harness, 'destroy') as destroy:
                    with self.assertRaisesRegex(ValueError, 'caller session unknown/invalid'):
                        harness.create(SimpleNamespace(slot=number, replace=replace, seed=seed), state.p)
                    stopped.assert_not_called();stage.assert_not_called();destroy.assert_not_called()
                self.assertEqual(state.calls, [])
                self.assertEqual(sorted(str(p.relative_to(state.home)) for p in state.home.rglob('*')), before)

    def test_missing_identity_cli_refuses_before_slot_locks_or_admission(self):
        for replace in [False, True]:
            argv = ['test_instances.py', 'create', '--slot', '4', '--seed', 'backup:/owned/store']
            if replace: argv.append('--replace')
            with patch.object(sys, 'argv', argv), patch.object(harness, 'checked') as checked, \
                 patch.object(harness, 'locked') as locked, patch.object(harness, 'create') as create:
                with self.assertRaisesRegex(ValueError, 'caller session unknown/invalid'):
                    harness.main()
                checked.assert_not_called();locked.assert_not_called();create.assert_not_called()

    def test_missing_tickets_refuse_before_slot_changes(self):
        # CL-359: a slot store copy without ticket keys is refused before stop/replace.
        with self.slot() as state, patch.dict(os.environ, CHECKLIST_TICKETS=''), \
             patch.object(harness, 'stopped') as stopped, patch.object(harness, 'stage_selection') as stage, \
             patch.object(harness, 'destroy') as destroy:
            with self.assertRaisesRegex(ValueError, 'register the new folder'):
                harness.create(SimpleNamespace(slot=4, replace=True, seed='empty', session_id='slot-fixture'), state.p)
            with self.assertRaisesRegex(ValueError, 'ticket keys must be'):
                harness.create(SimpleNamespace(slot=4, replace=True, seed='empty', session_id='slot-fixture',
                                               tickets=['not a key']), state.p)
            stopped.assert_not_called();stage.assert_not_called();destroy.assert_not_called()
            self.assertEqual(harness.load(state.p), {'slot': 4})
        argv = ['test_instances.py', 'create', '--slot', '4', '--seed', 'empty']
        with patch.object(sys, 'argv', argv), patch.dict(os.environ, CODEX_THREAD_ID='slot-fixture', CHECKLIST_TICKETS=''), \
             patch.object(harness, 'checked') as checked, patch.object(harness, 'locked') as locked, \
             patch.object(harness, 'create') as create:
            with self.assertRaisesRegex(ValueError, 'register the new folder'):
                harness.main()
            checked.assert_not_called();locked.assert_not_called();create.assert_not_called()
        with patch.object(sys, 'argv', argv + ['--ticket', 'CL-9', '--ticket', 'CL-8']), \
             patch.dict(os.environ, CODEX_THREAD_ID='slot-fixture', CHECKLIST_TICKETS=''), \
             patch.object(harness, 'checked'), patch.object(harness, 'locked'), patch.object(harness, 'create') as create:
            harness.main()
            self.assertEqual(create.call_args.args[0].tickets, ['CL-8', 'CL-9'])

    def test_replace_cleanup_failure_preserves_slot_and_never_copies_stage(self):
        with self.slot() as state, patch.object(harness, 'stopped'), \
             patch.object(harness, 'stage_selection', return_value=(state.home / 'stage', {'source_fingerprint': 'b' * 64})), \
             patch.object(harness, 'sign_identity', return_value='-'), \
             patch.object(harness, 'run', return_value=SimpleNamespace(
                 returncode=36, stdout='', stderr='preferences unavailable')) as run:
            with self.assertRaisesRegex(ValueError, 'preferences unavailable'):
                harness.create(SimpleNamespace(slot=4, replace=True, seed='empty', session_id='slot-fixture'), state.p)
            self.assertTrue(state.p['folder'].is_dir())
            self.assertEqual(harness.load(state.p), {'slot': 4})
            self.assertEqual(run.call_count, 1)
            self.assertEqual(run.call_args.args[0][0], 'defaults')

    def test_invalid_owner_or_round_refuses_before_replacing_slot(self):
        with self.slot() as state, patch.object(harness, 'stopped'), \
             patch.object(harness, 'stage_selection', return_value=(state.home / 'stage', {'source_fingerprint': 'b' * 64})), \
             patch.object(harness, 'sign_identity', return_value='-'), patch.object(harness, 'destroy') as destroy:
            for session_id in ['', '..', 'invalid/session']:
                with self.assertRaisesRegex(ValueError, 'session unknown'):
                    harness.create(SimpleNamespace(slot=4, replace=True, seed='empty', session_id=session_id), state.p)
            with patch.dict(os.environ, CODEX_THREAD_ID='host-session'):
                with self.assertRaisesRegex(ValueError, 'cannot override'):
                    harness.create(SimpleNamespace(slot=4, replace=True, seed='empty', session_id='other-session'), state.p)
            with patch.object(harness, 'stage_selection', return_value=(state.home / 'stage', {'source_fingerprint': 'short'})):
                with self.assertRaisesRegex(ValueError, 'fingerprint'):
                    harness.create(SimpleNamespace(slot=4, replace=True, seed='empty',
                        session_id='slot-fixture'), state.p)
            destroy.assert_not_called()
            self.assertEqual(harness.load(state.p), {'slot': 4})

    def test_existing_slot_without_replace_never_cleans_names(self):
        with self.slot() as state, patch.object(harness, 'stopped'), patch.object(harness, 'stage_selection') as stage:
            with self.assertRaisesRegex(ValueError, 'Slot exists'):
                harness.create(SimpleNamespace(slot=4, replace=False, seed='empty', session_id='slot-fixture'), state.p)
            self.assertEqual(state.calls, [])
            stage.assert_not_called(); state.stopped.assert_not_called()

    def test_missing_items_and_repeated_destroy_are_fine(self):
        with self.slot(populated=False) as state:
            first = harness.destroy(state.p)
            state.stopped.reset_mock()
            second = harness.destroy(state.p)
            for receipt in [first, second]:
                self.assertEqual(receipt['preference_domains_removed_count'], 0)
                self.assertEqual(receipt['preference_domains_missing'], [state.p['identifier']])
            self.assertEqual(first['trashed_count'], 1)
            self.assertEqual(second['trashed_count'], 0)

    def test_destroy_of_a_slot_from_before_cl374_makes_no_keychain_call(self):
        # The slot fake raises on security; a failed destroy would keep the folder.
        with self.slot() as state:
            metadata = harness.load(state.p)
            metadata.update(keychain=f'org.checklist.test{state.p["folder"].name[-1]}.enrollments', build_id='before-cl-374')
            harness.save(state.p, metadata)
            receipt = harness.destroy(state.p)
            self.assertEqual([call for call in state.calls if call[0] != 'defaults'], [])
            self.assertFalse(state.p['folder'].exists())
            self.assertEqual(receipt['keychain'], 'not touched; a leftover item of an older slot is ignored')
            self.assertIn('a leftover item of an older slot is ignored', state.output.getvalue())

    def test_destroy_source_has_no_keychain_command(self):
        source = Path(harness.__file__).read_text()
        for text in ['delete-generic-password', 'find-generic-password', "'security'", '"security"']:
            self.assertNotIn(text, source)

    def test_destroy_reads_and_changes_only_the_slots_own_preference_suites(self):
        with self.slot() as state:
            (state.preferences / 'com.example.other.plist').write_bytes(plistlib.dumps({'a': 1}))
            (state.preferences / 'org.checklist.app.plist').write_bytes(plistlib.dumps({'a': 1}))
            opened, read_bytes = [], Path.read_bytes
            def recording(path):
                opened.append(path.name); return read_bytes(path)
            with patch.object(Path, 'read_bytes', recording):
                harness.destroy(state.p)
            self.assertEqual({call[2] for call in state.calls}, set(state.domains))
            self.assertTrue(all(call[:2] == ['defaults', 'delete'] for call in state.calls))
            self.assertEqual([name for name in opened if name.endswith('.plist')], [])
            self.assertTrue((state.preferences / 'com.example.other.plist').exists())
            self.assertTrue((state.preferences / 'org.checklist.app.plist').exists())

    def test_changed_identity_is_refused_before_stop_or_cleanup(self):
        for key, value in [('label', 'org.checklist.coordination'), ('identifier', 'org.checklist.app'),
                           ('label', 'org.checklist.test3.coordination'), ('folder', Path('/outside/slot-4'))]:
            with self.subTest(key=key, value=value), self.slot() as state, patch.object(harness, 'run') as run:
                state.p[key] = value
                with self.assertRaisesRegex(ValueError, 'identity'): harness.destroy(state.p)
                state.stopped.assert_not_called(); run.assert_not_called()

    def test_preference_symlink_is_refused_before_cleanup(self):
        for kind in ['preference', 'saved-state']:
            with self.subTest(kind=kind), self.slot() as state:
                if kind == 'preference':
                    file = state.preferences / (state.domains[1] + '.plist')
                    file.unlink(); file.symlink_to(state.preferences / (state.preserved[0] + '.plist'))
                else:
                    state.saved.rmdir(); state.saved.symlink_to(state.preserved_state[0])
                with self.assertRaisesRegex(ValueError, 'symlink'): harness.destroy(state.p)
                self.assertEqual(state.calls, [])
                self.assertTrue(state.p['folder'].is_dir())

    def test_defaults_failure_or_remaining_plist_keeps_slot(self):
        for code in [0, 1, 2]:
            with self.subTest(code=code), self.slot() as state:
                def run(command, **kwargs):
                    return SimpleNamespace(returncode=code, stdout='', stderr='defaults failed')
                with patch.object(harness, 'run', side_effect=run):
                    with self.assertRaisesRegex(ValueError, 'preference'): harness.destroy(state.p)
                self.assertTrue(state.p['folder'].is_dir())

    def test_defaults_can_leave_an_empty_plist_that_destroy_removes(self):
        for code in [0, 1]:
            with self.subTest(defaults_exit=code), self.slot() as state:
                def run(command, **kwargs):
                    self.assertEqual(command[:2], ['defaults', 'delete'])
                    self.assertIn(command[2], state.domains)
                    (state.preferences / (command[2] + '.plist')).write_bytes(plistlib.dumps({}))
                    return SimpleNamespace(returncode=code, stdout='', stderr=(
                        f"Error: Domain '{command[2]}' not found.\nDefaults have not been changed.\n" if code else ''))
                with patch.object(harness, 'run', side_effect=run):
                    receipt = harness.destroy(state.p)
                self.assertEqual(receipt['preference_domains_removed'], sorted(state.domains))
                self.assertTrue(all(not (state.preferences / (domain + '.plist')).exists()
                                    for domain in state.domains))


class ExternalBindingOverlapCacheTests(unittest.TestCase):
    @contextmanager
    def fixture(self):
        with test_directory() as directory:
            base = Path(directory).resolve();external = base / 'projects/workspace';external.mkdir(parents=True)
            with patch.object(harness, 'LIVE', base / 'live'), patch.object(harness, 'DEFAULT_LIVE', base / 'live'), \
                 patch.object(harness, 'BASE', base / 'slots'):
                yield base, external

    def test_repeated_bindings_keep_occurrence_counts_and_recheck_at_release(self):
        with self.fixture() as (base, external):
            database = base / 'database.sqlite'
            records = [('project', {'id': 'project-' + str(i), 'root_path': str(external)}) for i in range(5)]
            store_fixture(database, records=records)
            with patch.object(harness, 'checklist_root_overlap', wraps=harness.checklist_root_overlap) as check:
                counts = harness.require_local_paths(database, base / 'destination')
            self.assertEqual(counts['external_project_path_occurrences'], 5)
            self.assertEqual(counts['external_overlap_cache_hits'], 4)
            self.assertEqual(counts['external_overlap_cache_entries'], 1)
            self.assertEqual(counts['external_overlap_filesystem_checks'], 2)
            self.assertEqual(check.call_count, 2)

    def test_late_binding_replacement_is_rechecked_and_new_invocation_has_no_cache(self):
        with self.fixture() as (base, external):
            cached = harness.ExternalBindingOverlapCache();self.assertFalse(cached.overlap(external, 'fixture'))
            external.rename(external.with_name('previous'));external.mkdir()
            self.assertFalse(cached.overlap(external, 'fixture'))
            cached.revalidate()
            self.assertEqual(cached.changed_since_inspection, 1)
            fresh = harness.ExternalBindingOverlapCache()
            self.assertFalse(fresh.overlap(external, 'new invocation'));fresh.revalidate()
            self.assertEqual(fresh.filesystem_checks, 2)

    def test_late_ancestor_replacement_is_rechecked_even_when_leaf_inode_is_preserved(self):
        with self.fixture() as (base, external):
            cached = harness.ExternalBindingOverlapCache();cached.overlap(external, 'fixture')
            leaf_identity = external.stat().st_ino
            parent = external.parent;previous = parent.with_name('previous-projects')
            parent.rename(previous);parent.mkdir();(previous / external.name).rename(external)
            self.assertEqual(external.stat().st_ino, leaf_identity)
            cached.revalidate()
            self.assertEqual(cached.changed_since_inspection, 1)

    def test_binding_that_changes_during_release_refuses(self):
        with self.fixture() as (_, external):
            cached = harness.ExternalBindingOverlapCache();cached.overlap(external, 'fixture')
            def replace_during_check(path):
                result = full_overlap(path)
                external.rename(external.with_name('previous'));external.mkdir()
                return result
            full_overlap = cached.full_overlap
            with patch.object(cached, 'full_overlap', side_effect=replace_during_check), \
                 self.assertRaisesRegex(ValueError, 'named ancestry changed during release'):
                cached.revalidate()

    def test_changed_checklist_roots_are_rechecked_at_release_and_in_new_invocations(self):
        with self.fixture() as (base, external):
            cached = harness.ExternalBindingOverlapCache();cached.overlap(external, 'fixture')
            cached.overlap(external, 'fixture')
            with patch.object(harness, 'LIVE', external):
                with self.assertRaisesRegex(ValueError, 'now overlaps'): cached.revalidate()
                fresh = harness.ExternalBindingOverlapCache()
                self.assertEqual(fresh.overlap(external, 'new invocation'), 'live')
                self.assertEqual(len(fresh.entries), 0)

    def test_entry_and_byte_bounds_fall_back_to_original_guards(self):
        with self.fixture() as (base, external):
            second = base / 'another';second.mkdir()
            cached = harness.ExternalBindingOverlapCache(maximum_entries=1)
            for path in [external, second, second, external]: self.assertFalse(cached.overlap(path, 'fixture'))
            cached.revalidate()
            self.assertEqual(len(cached.entries), 1);self.assertEqual(cached.hits, 1)
            self.assertEqual(cached.filesystem_checks, 4)
            uncached = harness.ExternalBindingOverlapCache(maximum_bytes=0)
            for _ in range(2): self.assertFalse(uncached.overlap(external, 'fixture'))
            uncached.revalidate()
            self.assertEqual(uncached.filesystem_checks, 2);self.assertEqual(uncached.entries, {})

    def test_managed_descriptors_never_use_the_external_binding_cache(self):
        with self.fixture() as (base, external):
            database = base / 'database.sqlite'
            first = attachment(external / 'objects/item');second = dict(first, id='second')
            store_fixture(database, records=[('attachment', first), ('attachment', second)])
            with patch.object(harness.ExternalBindingOverlapCache, 'overlap', side_effect=AssertionError('managed path cached')):
                counts = harness.require_local_paths(database, base / 'destination')
            self.assertEqual(counts['managed_unavailable_absolute'], 2)
            self.assertEqual(counts['external_overlap_cache_entries'], 0)


@unittest.skipUnless(os.environ.get('CHECKLIST_TEST_INSPECTION_BASE'),
                     'set CHECKLIST_TEST_INSPECTION_BASE to the pre-CL-515 test_instances.py')
class SeedInspectionDifferentialTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        path = Path(os.environ['CHECKLIST_TEST_INSPECTION_BASE'])
        baseline = importlib.util.spec_from_file_location('baseline_test_instances', path)
        cls.baseline = importlib.util.module_from_spec(baseline)
        baseline.loader.exec_module(cls.baseline)

    def decision(self, implementation, database, destination, live, slots):
        with patch.multiple(implementation, LIVE=live, DEFAULT_LIVE=live, BASE=slots):
            try:
                return 'allowed', implementation.require_local_paths(database, destination, source_root=live)
            except ValueError as error:
                return 'refused', str(error)

    def test_seed_decisions_and_exact_counts(self):
        with test_directory() as directory:
            base = Path(directory).resolve()
            live, slots, external = base / 'Café', base / 'slots', base / 'projects'
            destination, other = slots / 'slot-1/data', slots / 'slot-2/data'
            for path in [live / 'objects', other / 'objects', destination / 'objects', external]:
                path.mkdir(parents=True)
            (destination / 'objects/leaf').symlink_to(live / 'objects/missing')
            (destination / 'objects/répertoire').symlink_to(live / 'objects')
            (external / 'redirect').symlink_to(other)
            normalized = Path(unicodedata.normalize('NFD', str(live)))
            variants = [destination, other / 'objects/missing', live, live.parent, normalized,
                        live.with_name(live.name.upper()), external / 'redirect/missing', external / 'ordinary']
            firmlink = Path('/System/Volumes/Data' + str(live))
            if sys.platform == 'darwin' and firmlink.exists():
                variants.append(firmlink / 'objects/missing')
            cases = []
            for path in variants:
                cases.extend([
                    ('binding', [('project', {'id': 'project', 'root_path': str(path)})]),
                    ('managed absolute', [('attachment', attachment(path))]),
                    ('file URL', [('task', {'id': 'task', 'body': path.as_uri()})]),
                ])
            for value in ['objects/file', 'objects/missing/deep/file', 'objects/leaf', 'objects/LEAF',
                          'objects/' + unicodedata.normalize('NFD', 'répertoire') + '/file',
                          'objects/../outside', 'objects//file', 'icons/file', 'file:///outside/x',
                          'objects/contains-file:name', 'objects/contains-FİLE:name']:
                cases.append(('managed relative', [('attachment', attachment(value))]))
            for value in ['folder/file', '../escape', 'file:///outside/x', 'name//file']:
                cases.append(('capture', [('source_capture', {'id': 'capture', 'files': [{'path': value}]})]))
            cases.extend([
                ('inert manifest evidence', [('manifest', {'id': 'evidence', 'evidence': {
                    'notes': {'path': str(live), 'body': live.as_uri()}}})]),
                ('encoded path', [('task', {'id': 'task', 'body': json.dumps({'path': str(other)})})]),
                ('mixed accepted counts', [('attachment', attachment('objects/file')),
                    ('attachment', dict(attachment('objects/missing'), id='second')),
                    ('task', {'id': 'task', 'body': 'prefix FILE:///outside for display'}),
                    ('source_capture', {'id': 'capture', 'files': [{'path': 'folder/file'}]}),
                    ('project', {'id': 'first-project', 'root_path': str(external)}),
                    ('project', {'id': 'second-project', 'root_path': str(external)})]),
            ])
            decisions = set()
            for number, (label, records) in enumerate(cases):
                with self.subTest(label=label, number=number):
                    database = destination / f'fixture-{number}.sqlite'
                    store_fixture(database, 2, records)
                    with closing(sqlite3.connect(database)) as db, db:
                        db.create_collation('checklist_storage_v2', lambda a, b: (a > b) - (a < b))
                        db.execute('INSERT INTO commands VALUES (?, ?, ?, ?)',
                                   ('fixture', 'fixture', 'fixture', json.dumps({'path': str(live)})))
                    expected = self.decision(self.baseline, database, destination, live, slots)
                    decisions.add(expected[0])
                    self.assertEqual(self.decision(harness, database, destination, live, slots), expected)
            self.assertEqual(decisions, {'allowed', 'refused'})

    def test_snapshot_entry_point_checks_both_physical_layouts(self):
        captured = Path('source-captures/repo/capture/source')
        for prefix, leaf in itertools.product(['managed', ''], ['link', 'target']):
            with self.subTest(prefix=prefix, leaf=leaf), test_directory() as directory:
                outcomes = []
                for implementation in [self.baseline, harness]:
                    root = Path(directory).resolve() / implementation.__name__
                    root.mkdir()
                    value = root / 'data' / prefix / captured / leaf
                    records = [('task', {'id': 'task', 'output_path': str(value)})]
                    source, destination, manifest = SnapshotLogicTests().fixture(root, schema=2, records=records)
                    tree = source / 'managed' / captured
                    tree.mkdir(parents=True)
                    (tree / 'target').write_bytes(b'payload')
                    (tree / 'link').symlink_to('target')
                    for name, kind in [('target', 'file'), ('link', 'symlink')]:
                        payload = b'payload' if kind == 'file' else b'target'
                        descriptor = {'kind': kind, 'relativePath': str(captured / name), 'executable': False}
                        if kind == 'symlink':
                            descriptor['linkTarget'] = 'target'
                        manifest['objects'].append({
                            'sha256': harness.hashlib.sha256(payload).hexdigest(),
                            'size': len(payload), 'descriptor': descriptor})
                    (source / 'manifest.json').write_text(json.dumps(manifest))
                    try:
                        result = implementation.snapshot_seed(source, destination, current_schema=4)
                    except ValueError as error:
                        outcomes.append(('refused', str(error)))
                        if implementation is harness or prefix == 'managed':
                            self.assertFalse(any(destination.iterdir()))
                    else:
                        outcomes.append(('allowed', result['path_inspection']))
                        self.assertTrue((destination / captured / 'link').is_symlink())
                self.assertEqual(*outcomes)
                self.assertEqual(outcomes[0][0], 'refused' if leaf == 'link' else 'allowed')
                if leaf == 'link':
                    self.assertIn('stored file path through a symlink', outcomes[0][1])

    def test_replaced_leaf_is_rechecked_at_release(self):
        for redirects in [False, True]:
            with self.subTest(redirects=redirects), test_directory() as directory:
                base = Path(directory).resolve()
                live, slots = base / 'live', base / 'slots'
                live.mkdir()
                decisions = []
                project = base / 'external'
                for number, implementation in enumerate([self.baseline, harness]):
                    project.mkdir()
                    leaf = project / 'current'
                    leaf.write_text('before')
                    database = project / 'fixture.sqlite'
                    records = [('project', {'id': 'project-' + str(i), 'root_path': str(leaf)}) for i in range(3)]
                    store_fixture(database, 2, records)
                    release = implementation.ExternalBindingOverlapCache.revalidate
                    def replace(cache):
                        leaf.rename(leaf.with_name('previous'))
                        if redirects: leaf.symlink_to(live)
                        else: leaf.write_text('after')
                        release(cache)
                    with patch.object(implementation.ExternalBindingOverlapCache, 'revalidate', replace):
                        decisions.append(self.decision(implementation, database, slots / 'slot-1/data', live, slots))
                    project.rename(base / f'inspected-{number}')
                self.assertEqual(*decisions)
                if redirects: self.assertEqual(decisions[0][0], 'refused')
                else: self.assertEqual(decisions[0][1]['external_bindings_changed_since_inspection'], 1)


class SnapshotLogicTests(unittest.TestCase):
    def fixture(self, base, schema=0, records=()):
        source = base / 'snapshot-fixture'; source.mkdir()
        (source / 'managed/objects').mkdir(parents=True)
        store_fixture(source / 'database.sqlite', schema=schema, records=records)
        (source / 'managed/objects/file').write_bytes(b'managed')
        manifest = {'format': 1, 'kind': 'checklist-store-snapshot', 'operationID': '10000000-0000-4000-8000-000000000001',
                    'storeID': '20000000-0000-4000-8000-000000000002', 'sourceRoot': '/owned/source', 'schema': schema,
                    'databaseSHA256': harness.sha(source / 'database.sqlite'), 'databaseSize': (source / 'database.sqlite').stat().st_size,
                    'objects': [{'sha256': harness.sha(source / 'managed/objects/file'), 'size': 7,
                                 'descriptor': {'kind': 'file', 'relativePath': 'objects/file', 'executable': False}}]}
        (source / 'manifest.json').write_text(json.dumps(manifest))
        (source / 'intent.json').write_text(json.dumps({'format': '1', 'kind': manifest['kind'],
            'operation_id': manifest['operationID'], 'store_id': manifest['storeID'], 'source_root': manifest['sourceRoot']}))
        destination = base / 'data'; destination.mkdir()
        return source, destination, manifest

    def test_verified_snapshot_maps_layout_without_editing_database(self):
        with test_directory() as directory:
            source, destination, manifest = self.fixture(Path(directory).resolve())
            seed = harness.snapshot_seed(source, destination)
            self.assertEqual((destination / 'checklist.sqlite').read_bytes(), (source / 'database.sqlite').read_bytes())
            self.assertEqual((destination / 'objects/file').read_bytes(), b'managed')
            self.assertEqual(seed['source_hash'], harness.sha(source / 'manifest.json'))
            self.assertFalse(seed['live_snapshot'])
            self.assertFalse((destination / 'checklist-store.identity.json').exists())

    def test_compact_format_two_seed_and_invalid_tables(self):
        # Same wire rows as the Swift codec: content is shared, paths/authority
        # are reconstructed exactly before ordinary hash/membership validation.
        with test_directory() as directory:
            source, destination, manifest = self.fixture(Path(directory).resolve(), schema=3)
            entry = manifest['objects'][0]
            strings = [entry['descriptor']['relativePath'], 'file', entry['sha256']]
            table = dict(strings=[[0, s] for s in strings], contents=[[2, 7]],
                         entries=[[0, 1, -1, -1, 0, -1, 0]])
            manifest.update(format=2, objects=table)
            (source / 'manifest.json').write_text(json.dumps(manifest))
            intent = json.loads((source / 'intent.json').read_text()); intent['format'] = '2'
            (source / 'intent.json').write_text(json.dumps(intent))
            seed = harness.snapshot_seed(source, destination, current_schema=3)
            self.assertTrue(seed['current_schema_no_migration'])
            self.assertEqual((destination / 'objects/file').read_bytes(), b'managed')
            for field, value in [('strings', [[1, 'bad']]), ('contents', [[2, 7], [2, 7]]),
                                 ('entries', [[99, 1, -1, -1, 0, -1, 0]]),
                                 ('entries', [[0, 1, -2, -1, 0, -1, 0]]),
                                 ('entries', [[0, 1, -1, -1, 2, -1, 0]])]:
                with self.subTest(field=field, value=value):
                    bad = dict(table); bad[field] = value
                    with self.assertRaises(ValueError): harness.snapshot_objects(dict(format=2, objects=bad))

    def test_agent_current_snapshot_family_counts_and_no_migration_seed(self):
        with test_directory() as directory:
            source, destination, manifest = self.fixture(Path(directory).resolve(), schema=3)
            observation = harness.database_observation(source / 'database.sqlite')
            manifest.update(recordFamilies={'project': 0, 'task': 0}, tableRows=observation['table_rows'])
            (source / 'manifest.json').write_text(json.dumps(manifest))
            seed = harness.snapshot_seed(source, destination, current_schema=3)
            self.assertTrue(seed['current_schema_no_migration'])
            self.assertEqual(harness.sha(destination / 'checklist.sqlite'), manifest['databaseSHA256'])
            self.assertEqual(harness.database_observation(destination / 'checklist.sqlite')['schema'], 3)

    def test_manifest_count_mismatch_refuses_before_seed_bytes(self):
        for field, value in [('recordFamilies', {'task': 1}), ('tableRows', {'records': 99})]:
            with self.subTest(field=field), test_directory() as directory:
                source, destination, manifest = self.fixture(Path(directory).resolve(), schema=3)
                manifest[field] = value
                (source / 'manifest.json').write_text(json.dumps(manifest))
                with self.assertRaisesRegex(ValueError, 'counts mismatch'):
                    harness.snapshot_seed(source, destination)
                self.assertEqual(list(destination.iterdir()), [])

    def test_bad_hash_and_extra_file_refuse_before_materialization(self):
        for fault in ['hash', 'extra']:
            with self.subTest(fault=fault), test_directory() as directory:
                source, destination, manifest = self.fixture(Path(directory).resolve())
                if fault == 'hash': (source / 'managed/objects/file').write_bytes(b'changed')
                else: (source / 'connections.json').write_text('must not copy')
                with self.assertRaises(ValueError): harness.snapshot_seed(source, destination)
                self.assertEqual(list(destination.iterdir()), [])

    def test_schema_four_backup_on_schema_four_stage_needs_no_migration(self):
        with test_directory() as directory:
            source, destination, manifest = self.fixture(Path(directory).resolve(), schema=4, records=[('attachment', attachment('objects/file'))])
            observation = harness.database_observation(source / 'database.sqlite')
            manifest.update(recordFamilies={'attachment': 1, 'task': 0}, tableRows=observation['table_rows'])
            (source / 'manifest.json').write_text(json.dumps(manifest))
            seed = harness.snapshot_seed(source, destination, current_schema=4)
            self.assertTrue(seed['current_schema_no_migration'])
            self.assertEqual(seed['before_start']['schema'], 4)
            self.assertEqual(seed['path_inspection']['managed_relative'], 1)
            self.assertEqual(harness.sha(destination / 'checklist.sqlite'), manifest['databaseSHA256'])
            self.assertEqual(json.loads((destination / 'checklist-store.identity.json').read_text())['schema_revision'], 4)

    def test_older_schemas_on_schema_four_stage_are_migrations(self):
        for schema in [0, 2, 3]:
            with self.subTest(schema=schema), test_directory() as directory:
                source, destination, manifest = self.fixture(Path(directory).resolve(), schema=schema)
                seed = harness.snapshot_seed(source, destination, current_schema=4)
                self.assertFalse(seed['current_schema_no_migration'])
                self.assertEqual(harness.sha(destination / 'checklist.sqlite'), manifest['databaseSHA256'])

    def test_schema_newer_than_stage_refuses_before_seed_bytes(self):
        with test_directory() as directory:
            source, destination, _ = self.fixture(Path(directory).resolve(), schema=5)
            with self.assertRaisesRegex(ValueError, r'Snapshot schema 5 is newer than the staged build supports \(schema 4\)'):
                harness.snapshot_seed(source, destination, current_schema=4)
            self.assertEqual(list(destination.iterdir()), [])
        for value in [-1, '3', None]:
            with self.subTest(value=value), test_directory() as directory:
                source, destination, manifest = self.fixture(Path(directory).resolve(), schema=3)
                manifest['schema'] = value
                (source / 'manifest.json').write_text(json.dumps(manifest))
                with self.assertRaisesRegex(ValueError, 'Unsupported snapshot schema'):
                    harness.snapshot_seed(source, destination, current_schema=4)

    def test_default_current_schema_is_the_source_tree_constant(self):
        current = harness.storage_schema(harness.REPO / harness.SCHEMA_SOURCE)
        self.assertGreaterEqual(current, 4)
        with test_directory() as directory:
            source, destination, _ = self.fixture(Path(directory).resolve(), schema=current)
            self.assertTrue(harness.snapshot_seed(source, destination)['current_schema_no_migration'])

    def test_current_identity_comes_from_copied_database(self):
        with test_directory() as directory:
            source, destination, manifest = self.fixture(Path(directory).resolve(), schema=2)
            identity = harness.database_observation(source / 'database.sqlite')['identity']
            harness.snapshot_seed(source, destination)
            self.assertEqual(json.loads((destination / 'checklist-store.identity.json').read_text()), identity)


class SeedFilePerformanceTests(unittest.TestCase):
    def test_inode_cache_is_pass_local_and_invalidates_even_with_restored_mtime(self):
        with test_directory() as directory:
            root = Path(directory).resolve(); (root / 'objects').mkdir()
            first = root / 'objects/first'; first.write_bytes(b'first')
            second = root / 'objects/second'; os.link(first, second)
            with harness.SeedFileTree(root) as tree:
                digest = tree.digest('objects/first')
                self.assertEqual(tree.digest('objects/second'), digest)
                self.assertEqual(tree.hashed_bytes, 5)
                before = first.stat(); first.write_bytes(b'other')
                os.utime(first, ns=(before.st_atime_ns, before.st_mtime_ns))
                self.assertNotEqual(tree.digest('objects/second'), digest)
            with harness.SeedFileTree(root) as independent:
                self.assertEqual(independent.digest('objects/first'), (harness.sha(first), 5))
                self.assertEqual(independent.hashed_bytes, 5)

    def test_open_never_follows_file_or_directory_links(self):
        with test_directory() as directory:
            root = Path(directory).resolve(); outside = root / 'outside'; outside.mkdir()
            (outside / 'file').write_bytes(b'outside')
            (root / 'objects').symlink_to(outside)
            (root / 'file').symlink_to(outside / 'file')
            with harness.SeedFileTree(root) as tree:
                for relative in ['objects/file', 'file', '../outside/file', '/outside/file']:
                    with self.subTest(relative=relative), self.assertRaises(ValueError): tree.digest(relative)

    def test_copy_independently_rejects_payload_changed_after_source_verification(self):
        with test_directory() as directory:
            source, destination, manifest = SnapshotLogicTests().fixture(Path(directory).resolve())
            item = manifest['objects'][0]
            entries = [('managed/objects/file', item['sha256'], item['size'], item['descriptor'])]
            harness.verify_snapshot_files(source, entries)
            (source / 'managed/objects/file').write_bytes(b'damaged')
            with self.assertRaisesRegex(ValueError, 'Copy verification'):
                harness.copy_snapshot_files(source, destination, entries)

    def test_cached_directory_cannot_hide_a_replaced_path(self):
        with test_directory() as directory:
            root = Path(directory).resolve(); (root / 'objects').mkdir()
            (root / 'objects/file').write_bytes(b'original')
            with self.assertRaisesRegex(ValueError, 'directory changed'):
                with harness.SeedFileTree(root) as tree:
                    tree.digest('objects/file')
                    (root / 'objects').rename(root / 'old')
                    (root / 'objects').mkdir(); (root / 'objects/file').write_bytes(b'replacement')

    def test_parallel_verification_and_copy_bound_directory_cache(self):
        with test_directory() as directory:
            root = Path(directory).resolve(); source = root / 'source'; source.mkdir()
            destination = root / 'copy'; destination.mkdir(); entries = []
            for n in range(320):
                name = f'objects/directory-{n}/file'; path = source / name
                path.parent.mkdir(parents=True); path.write_bytes(f'bytes-{n}'.encode())
                descriptor = dict(relativePath=name, kind='file', executable=n % 2 == 0)
                entries.append((name, harness.sha(path), path.stat().st_size, descriptor))
            self.assertEqual(harness.verify_snapshot_files(source, entries)['entries'], 320)
            harness.copy_snapshot_files(source, destination, entries)
            for name, digest, size, descriptor in entries:
                self.assertEqual((harness.sha(destination / name), (destination / name).stat().st_size), (digest, size))
                self.assertEqual(bool((destination / name).stat().st_mode & 0o111), descriptor['executable'])
            with harness.SeedFileTree(destination) as tree:
                for name, *_ in entries: tree.digest(name)
                self.assertLessEqual(len(tree.directories), 16)


class RestoredSeedTests(unittest.TestCase):
    def setUp(self):
        # Origin discovery must never enumerate the developer's real backups.
        directory = test_directory();self.addCleanup(directory.cleanup)
        for name in ['LIVE', 'DEFAULT_LIVE']:
            patched = patch.object(harness, name, Path(directory.name).resolve() / name)
            patched.start();self.addCleanup(patched.stop)

    def fixture(self, base, schema=3):
        source = base / 'restore' / ('restored-' + 'a' * 32); source.mkdir(parents=True)
        records = [('session', {'id': 'session', 'state': 'revoked', 'authorization_generation': 'new-generation', 'restore_quarantined': True}),
                   ('task', {'id': 'task', 'active_attempt_id': 'attempt', 'recovery_required': True}),
                   ('attempt', {'id': 'attempt', 'state': 'active', 'recovery_required': True}),
                   ('delivery', {'id': 'delivery', 'state': 'quarantined', 'push_state': 'quarantined', 'restore_prior_state': 'queued'})]
        identity = store_fixture(source / 'checklist.sqlite', schema, records)
        receipt = {'format': 1, 'state': 'complete', 'command_id': '10000000-0000-4000-8000-000000000001',
                   'principal': 'owner:fixture', 'intent_digest': 'b' * 64, 'manifest_sha256': 'c' * 64,
                   'source_store_id': identity['logical_store_id'], 'incarnation': identity['incarnation'],
                   'restored_at': '2026-10-24T00:00:00Z', 'dispatch': 'quarantined'}
        with closing(sqlite3.connect(source / 'checklist.sqlite')) as db, db:
            db.create_collation('checklist_storage_v2', lambda a, b: (a.encode() > b.encode()) - (a.encode() < b.encode()))
            db.executemany('INSERT INTO metadata VALUES (?,?)', [('incarnation', identity['incarnation']), ('restore_receipt', json.dumps(receipt))])
        (source / 'checklist-store.identity.json').write_text(json.dumps(identity))
        receipt['database_sha256'] = harness.sha(source / 'checklist.sqlite')
        (source / 'restore-receipt.json').write_text(json.dumps(receipt))
        (source / 'objects').mkdir();(source / 'objects/file').write_bytes(b'managed')
        destination = base / 'copy';destination.mkdir()
        return source, destination, receipt

    def origin_fixture(self, base, snapshot_format=2, records=(), summaries=(), schema=3):
        source, destination, receipt = self.fixture(base, schema)
        destination.rmdir();destination = base / 'slots/slot-4/data';destination.mkdir(parents=True)
        origin = base / 'Checklist'
        manifest_file = origin / 'backups/snapshot-fixture/manifest.json'
        manifest_file.parent.mkdir(parents=True)
        manifest = {'format': snapshot_format, 'kind': 'checklist-store-snapshot', 'schema': schema,
                    'storeID': receipt['source_store_id'], 'sourceRoot': str(origin)}
        manifest_file.write_text(json.dumps(manifest))
        receipt['manifest_sha256'] = harness.sha(manifest_file)
        self.update_restored_fixture(source, receipt, records, summaries)
        return source, destination, receipt, origin, manifest_file

    def update_restored_fixture(self, source, receipt, records=(), summaries=()):
        with closing(sqlite3.connect(source / 'checklist.sqlite')) as db, db:
            db.create_collation('checklist_storage_v2', lambda a, b: (a.encode() > b.encode()) - (a.encode() < b.encode()))
            for kind, record in records:
                db.execute('INSERT INTO records VALUES (?,?,?,?,?)', (record['id'], None, kind, 1, json.dumps(record)))
            for key, summary in summaries:
                db.execute('INSERT OR REPLACE INTO metadata VALUES (?,?)', (key, json.dumps(summary)))
            db.execute("UPDATE metadata SET value=? WHERE key='restore_receipt'",
                       (json.dumps({k: v for k, v in receipt.items() if k != 'database_sha256'}),))
        receipt['database_sha256'] = harness.sha(source / 'checklist.sqlite')
        (source / 'restore-receipt.json').write_text(json.dumps(receipt))

    def test_restored_source_backup_summary_is_receipt_bound_and_byte_preserving(self):
        for snapshot_format in [1, 2]:
            with self.subTest(format=snapshot_format), test_directory() as directory:
                base = Path(directory).resolve()
                source, destination, receipt, origin, manifest = self.origin_fixture(base, snapshot_format)
                key = 'storage-last-verified-backup'
                summary = {'path': str(origin / 'backups/snapshot-earlier'), 'source_root': str(origin)}
                self.update_restored_fixture(source, receipt, summaries=[(key, summary)])
                before = harness.restored_inventory(source)
                with patch.object(harness, 'LIVE', origin), patch.object(harness, 'DEFAULT_LIVE', origin):
                    seed = harness.restored_seed(source, destination)
                self.assertEqual(seed['source_root'], str(origin))
                self.assertEqual(seed['source_manifest'], str(manifest))
                self.assertEqual(seed['source_summary_paths'], {key: summary})
                self.assertEqual(harness.restored_inventory(source), before)
                self.assertEqual(harness.restored_inventory(destination), before)

    def test_restored_summary_exception_requires_live_origin_snapshot(self):
        # CL-276 review 18111a9a: a receipt-matching manifest from a non-live origin
        # (for example another test slot) keeps managed-origin checks but no summary exception.
        for snapshot_format in [1, 2]:
            with self.subTest(format=snapshot_format), test_directory() as directory:
                base = Path(directory).resolve()
                source, destination, receipt, origin, manifest = self.origin_fixture(base, snapshot_format)
                live = base / 'live-elsewhere'
                with patch.object(harness, 'LIVE', live), patch.object(harness, 'DEFAULT_LIVE', origin):
                    seed = harness.restored_seed(source, destination)
                self.assertEqual(seed['source_manifest'], str(manifest))
                self.assertEqual(seed['source_root'], str(origin))
                self.assertFalse(seed['live_snapshot'])
                self.assertEqual(seed['source_summary_paths'], {})
                key = 'storage-last-verified-backup'
                summary = {'path': str(origin / 'backups/snapshot-earlier'), 'source_root': str(origin)}
                self.update_restored_fixture(source, receipt, summaries=[(key, summary)])
                again = base / 'slots/slot-4/data-again'; again.mkdir(parents=True)
                before = harness.restored_inventory(source)
                with patch.object(harness, 'LIVE', live), patch.object(harness, 'DEFAULT_LIVE', origin):
                    with self.assertRaises(ValueError):
                        harness.restored_seed(source, again)
                self.assertEqual(harness.restored_inventory(source), before)
                with patch.object(harness, 'LIVE', origin), patch.object(harness, 'DEFAULT_LIVE', origin):
                    self.assertTrue(harness.restored_seed(source, again)['live_snapshot'])

    def test_restored_source_capture_paths_use_verified_origin_and_local_copy(self):
        for snapshot_format in [1, 2]:
            with self.subTest(format=snapshot_format), test_directory() as directory:
                base = Path(directory).resolve()
                source, destination, receipt, origin, _ = self.origin_fixture(base, snapshot_format)
                relative = 'source-captures/project/capture/source'
                capture = source / relative;capture.mkdir(parents=True)
                (capture / 'file').write_bytes(b'captured bytes')
                record = {'id': 'manifest', 'evidence': {'source_capture': {'snapshot_path': str(origin / relative)}}}
                self.update_restored_fixture(source, receipt, records=[('manifest', record)])
                before = harness.restored_inventory(source)
                with patch.object(harness, 'LIVE', origin), patch.object(harness, 'DEFAULT_LIVE', origin):
                    seed = harness.restored_seed(source, destination)
                self.assertEqual(seed['path_inspection']['managed_origin_absolute'], 1)
                self.assertFalse((origin / relative).exists())  # Origin bytes are never consulted.
                self.assertEqual(harness.restored_inventory(source), before)
                self.assertEqual(harness.restored_inventory(destination), before)

    def test_restored_origin_does_not_admit_unrelated_roots_or_unsafe_local_links(self):
        for case in ['managed', 'summary', 'local_link']:
            with self.subTest(case=case), test_directory() as directory:
                base = Path(directory).resolve()
                source, destination, receipt, origin, _ = self.origin_fixture(base)
                unrelated = base / 'Checklist Test Instances/slot-2/data'
                path = unrelated / 'source-captures/project/capture/source'
                summaries = []
                records = [('manifest', {'id': 'manifest', 'evidence': {'source_capture': {'snapshot_path': str(path)}}})]
                expected = 'managed path into a different Checklist data root'
                if case == 'summary':
                    records = [];summaries = [('storage-last-verified-backup', {'path': str(unrelated / 'backups/snapshot-other')})]
                    expected = 'outside the destination slot root'
                elif case == 'local_link':
                    capture = source / 'source-captures/project/capture/source';capture.mkdir(parents=True)
                    (capture / 'file').write_bytes(b'captured bytes')
                    (capture / 'link').symlink_to('file')
                    records[0][1]['evidence']['source_capture']['snapshot_path'] = str(origin / capture.relative_to(source) / 'link')
                    expected = 'stored file path through a symlink'
                self.update_restored_fixture(source, receipt, records, summaries)
                before = harness.restored_inventory(source)
                with patch.object(harness, 'LIVE', origin), patch.object(harness, 'DEFAULT_LIVE', origin), \
                     patch.object(harness, 'BASE', unrelated.parent.parent):
                    with self.assertRaisesRegex(ValueError, expected): harness.restored_seed(source, destination)
                self.assertEqual(list(destination.iterdir()), [])
                self.assertEqual(harness.restored_inventory(source), before)

    def test_restored_source_manifest_requires_matching_hash_store_schema_and_safe_root(self):
        for case in ['hash', 'missing', 'symlink', 'unpublished', 'store', 'schema', 'relative', 'traversal']:
            with self.subTest(case=case), test_directory() as directory:
                base = Path(directory).resolve()
                source, destination, receipt, origin, manifest = self.origin_fixture(base)
                summary = {'path': str(origin / 'backups/snapshot-earlier'), 'source_root': str(origin)}
                if case == 'hash': manifest.write_text(manifest.read_text() + '\n')
                elif case == 'missing': manifest.unlink()
                elif case == 'symlink':
                    other = base / 'manifest.json';manifest.rename(other);manifest.symlink_to(other)
                elif case == 'unpublished': manifest.parent.rename(manifest.parent.with_name('.snapshot-incomplete-fixture'))
                else:
                    value = json.loads(manifest.read_text())
                    if case == 'store': value['storeID'] = '10000000-0000-4000-8000-000000000001'
                    elif case == 'schema': value['schema'] = 2
                    elif case == 'relative': value['sourceRoot'] = 'Checklist'
                    else: value['sourceRoot'] = str(origin / '../Checklist')
                    manifest.write_text(json.dumps(value));receipt['manifest_sha256'] = harness.sha(manifest)
                self.update_restored_fixture(source, receipt, summaries=[('storage-last-verified-backup', summary)])
                before = harness.restored_inventory(source)
                with patch.object(harness, 'LIVE', origin), patch.object(harness, 'DEFAULT_LIVE', origin):
                    with self.assertRaises(ValueError): harness.restored_seed(source, destination)
                self.assertEqual(list(destination.iterdir()), [])
                self.assertEqual(harness.restored_inventory(source), before)

    def test_restoring_installation_qualification_manifest_supplies_origin(self):
        with test_directory() as directory:
            base = Path(directory).resolve()
            source, destination, _, origin, manifest = self.origin_fixture(base)
            target = base / 'backups/qualification-fixture/snapshot-fixture/manifest.json'
            target.parent.mkdir(parents=True);manifest.rename(target)
            with patch.object(harness, 'LIVE', base / 'other-live'), patch.object(harness, 'DEFAULT_LIVE', base / 'default-live'):
                seed = harness.restored_seed(source, destination)
            self.assertEqual(seed['source_root'], str(origin))
            self.assertEqual(seed['source_manifest'], str(target))

    def test_restored_summary_start_retains_exact_source_values_without_reopening_manifest(self):
        with test_directory() as directory:
            base = Path(directory).resolve()
            source, destination, receipt, origin, manifest = self.origin_fixture(base)
            key = 'storage-last-verified-backup'
            summary = {'path': str(origin / 'backups/snapshot-earlier'), 'source_root': str(origin)}
            self.update_restored_fixture(source, receipt, summaries=[(key, summary)])
            with patch.object(harness, 'LIVE', origin), patch.object(harness, 'DEFAULT_LIVE', origin), \
                 patch.object(harness, 'BASE', destination.parent.parent):
                p = harness.checked(4)
                seed = harness.restored_seed(source, destination)
                harness.save(p, {'slot': 4, 'stage_path': str(base / 'stage'), 'mode': 'stopped', 'seed': seed})
                manifest.unlink()
                before = harness.sha(destination / 'checklist.sqlite')
                with patch.object(harness, 'bundle_check', return_value={}), patch.object(harness, 'require_managed_path_support', return_value=4), \
                     patch.object(harness, 'launch_state', return_value={'registered': True}), \
                     patch.object(harness, 'processes', return_value={'app': [], 'service': [], 'cli': []}), \
                     patch.object(harness, 'service_status') as health, patch.object(harness, 'run') as run:
                    harness.start(SimpleNamespace(slot=4, gui=False), p)
                    harness.start(SimpleNamespace(slot=4, gui=False), p)
                    self.assertEqual(health.call_count, 2)
                    self.assertEqual(harness.sha(destination / 'checklist.sqlite'), before)
                    changed = dict(summary, path=str(origin / 'backups/snapshot-new'))
                    self.update_restored_fixture(destination, receipt, summaries=[(key, changed)])
                    with self.assertRaisesRegex(ValueError, 'outside the destination slot root'):
                        harness.start(SimpleNamespace(slot=4, gui=False), p)
                    self.assertEqual(health.call_count, 2);run.assert_not_called()

    def test_valid_seed_preserves_bytes_incarnation_fences_and_receipt(self):
        with test_directory() as directory:
            source, destination, receipt = self.fixture(Path(directory).resolve())
            original = harness.restored_inventory(source)
            seed = harness.restored_seed(source, destination, current_schema=3)
            self.assertEqual(harness.restored_inventory(destination), original)
            self.assertEqual(harness.restored_inventory(source), original)
            self.assertEqual(seed['kind'], 'restored')
            self.assertEqual(seed['restore_job'], receipt['command_id'])
            self.assertEqual(seed['database_sha256'], harness.sha(destination / 'checklist.sqlite'))
            self.assertEqual(seed['receipt_sha256'], harness.sha(source / 'restore-receipt.json'))
            self.assertEqual(seed['manifest_sha256'], receipt['manifest_sha256'])
            self.assertTrue(seed['current_schema_no_migration'])
            self.assertEqual(seed['before_start']['identity']['incarnation'], receipt['incarnation'])
            with closing(sqlite3.connect(destination / 'checklist.sqlite')) as db:
                values = {kind: json.loads(raw) for kind, raw in db.execute('SELECT type,data FROM records')}
            self.assertEqual(values['session']['state'], 'revoked')
            self.assertTrue(values['attempt']['recovery_required'])
            self.assertTrue(values['task']['recovery_required'])
            self.assertEqual(values['delivery']['state'], 'quarantined')

    def test_schema_four_restored_seed_on_schema_four_stage(self):
        with test_directory() as directory:
            base = Path(directory).resolve()
            source, destination, receipt, origin, manifest_file = self.origin_fixture(base, schema=4)
            original = harness.restored_inventory(source)
            with patch.object(harness, 'LIVE', origin):
                seed = harness.restored_seed(source, destination, current_schema=4)
            self.assertTrue(seed['current_schema_no_migration'])
            self.assertEqual(seed['before_start']['schema'], 4)
            self.assertEqual(seed['source_manifest'], str(manifest_file))
            self.assertEqual(harness.restored_inventory(destination), original)
            self.assertEqual(json.loads((destination / 'checklist-store.identity.json').read_text())['schema_revision'], 4)

    def test_restored_schema_three_on_schema_four_stage_is_a_migration(self):
        with test_directory() as directory:
            source, destination, _ = self.fixture(Path(directory).resolve(), 3)
            self.assertFalse(harness.restored_seed(source, destination, current_schema=4)['current_schema_no_migration'])

    def test_restored_schema_newer_than_stage_or_mismatched_manifest_refuses(self):
        with test_directory() as directory:
            source, destination, _ = self.fixture(Path(directory).resolve(), 5)
            with self.assertRaisesRegex(ValueError, r'Restored database schema 5 is newer than the staged build supports \(schema 4\)'):
                harness.restored_seed(source, destination, current_schema=4)
            self.assertEqual(list(destination.iterdir()), [])
        with test_directory() as directory:
            # The origin manifest must name the restored database's schema.
            source, destination, receipt, origin, manifest_file = self.origin_fixture(Path(directory).resolve(), schema=4)
            manifest = json.loads(manifest_file.read_text());manifest['schema'] = 3
            manifest_file.write_text(json.dumps(manifest));receipt['manifest_sha256'] = harness.sha(manifest_file)
            self.update_restored_fixture(source, receipt)
            with patch.object(harness, 'LIVE', origin), self.assertRaisesRegex(ValueError, 'source manifest does not match'):
                harness.restored_seed(source, destination, current_schema=4)

    def test_unvalidated_and_non_restore_folders_refuse(self):
        for fault in ['no_receipt', 'incomplete', 'non_restore', 'staging', 'identity', 'database', 'db_receipt']:
            with self.subTest(fault=fault), test_directory() as directory:
                base = Path(directory).resolve(); source, destination, receipt = self.fixture(base)
                if fault == 'no_receipt': (source / 'restore-receipt.json').unlink()
                elif fault == 'incomplete':
                    receipt['state'] = 'pending';(source / 'restore-receipt.json').write_text(json.dumps(receipt))
                elif fault in ['non_restore', 'staging']:
                    target = base / ('non-restore' if fault == 'non_restore' else '.restore-staging-' + 'a' * 32)
                    source.rename(target);source = target
                elif fault == 'identity': (source / 'checklist-store.identity.json').write_text('{}')
                elif fault == 'database':
                    with (source / 'checklist.sqlite').open('ab') as file: file.write(b'changed')
                else:
                    receipt['principal'] = 'other';(source / 'restore-receipt.json').write_text(json.dumps(receipt))
                with self.assertRaises(ValueError): harness.restored_seed(source, destination)
                self.assertEqual(list(destination.iterdir()), [])

    def test_live_default_live_traversal_and_alias_refuse_before_read(self):
        with test_directory() as directory:
            base = Path(directory).resolve();live = base / 'live';default = base / 'default';live.mkdir();default.mkdir()
            (base / 'alias').symlink_to(live)
            with patch.object(harness, 'LIVE', live), patch.object(harness, 'DEFAULT_LIVE', default), patch.object(harness, 'restored_inventory') as inventory:
                for source in [live, live / 'restore/restored-job', default, base / 'alias', base / 'x/../restore/restored-job']:
                    with self.subTest(source=source), self.assertRaises(ValueError): harness.restored_seed(source, base / 'copy')
                inventory.assert_not_called()

    def test_runtime_credentials_wal_unsafe_paths_and_special_files_refuse(self):
        for fault in ['connections.json', 'checklist.sqlite-wal', 'symlink', 'directory_link', 'fifo']:
            with self.subTest(fault=fault), test_directory() as directory:
                source, destination, _ = self.fixture(Path(directory).resolve())
                if fault == 'symlink': (source / 'objects/link').symlink_to('/etc/passwd')
                elif fault == 'directory_link': (source / 'objects/alias').symlink_to(destination, target_is_directory=True)
                elif fault == 'fifo': os.mkfifo(source / 'objects/fifo')
                else: (source / fault).write_text('not a restored publication')
                with self.assertRaises(ValueError): harness.restored_seed(source, destination)
                self.assertEqual(list(destination.iterdir()), [])

    def test_capture_links_are_copied_without_following(self):
        with test_directory() as directory:
            source, destination, _ = self.fixture(Path(directory).resolve())
            capture = source / 'source-captures/project/capture/source';capture.mkdir(parents=True)
            (capture / 'file').write_bytes(b'capture');(capture / 'link').symlink_to('file')
            harness.restored_seed(source, destination)
            self.assertTrue((destination / 'source-captures/project/capture/source/link').is_symlink())

    def test_capture_links_cannot_escape_cycle_or_target_missing_bytes(self):
        for target in ['../../../../outside', 'missing', 'link']:
            with self.subTest(target=target), test_directory() as directory:
                source, destination, _ = self.fixture(Path(directory).resolve())
                capture = source / 'source-captures/project/capture/source';capture.mkdir(parents=True)
                (capture / 'link').symlink_to(target)
                with self.assertRaises(ValueError): harness.restored_seed(source, destination)
                self.assertEqual(list(destination.iterdir()), [])

    def test_restored_start_uses_normal_signed_preflight_and_service(self):
        with test_directory() as directory, patch.object(harness, 'BASE', Path(directory).resolve() / 'slots'):
            base = Path(directory).resolve();p = harness.checked(4);p['data'].mkdir(parents=True)
            source, destination, _ = self.fixture(base)
            seed = harness.restored_seed(source, destination, p['data'])
            harness.shutil.copytree(destination, p['data'], dirs_exist_ok=True)
            harness.save(p, {'slot': 4, 'stage_path': str(base / 'stage'), 'mode': 'stopped', 'seed': seed})
            before = harness.sha(p['data'] / 'checklist.sqlite')
            with patch.object(harness, 'bundle_check', return_value={'inputs': [{'path': harness.SLOT_START_SOURCE}]}) as bundle, patch.object(harness, 'require_managed_path_support', return_value=4) as stage, patch.object(harness, 'launch_state', return_value={'registered': False}), patch.object(harness, 'processes', return_value={'app': [], 'service': [], 'cli': []}), patch.object(harness, 'service_status') as health, patch.object(harness, 'run') as run:
                harness.start(SimpleNamespace(slot=4, gui=False), p)
            bundle.assert_called_once();stage.assert_called_once();health.assert_called_once()
            self.assertEqual(run.call_args.args[0][:2], ['launchctl', 'bootstrap'])
            self.assertEqual(harness.sha(p['data'] / 'checklist.sqlite'), before)
            self.assertEqual(harness.load(p)['mode'], 'headless')

    def test_copy_corruption_is_refused(self):
        with test_directory() as directory:
            source, destination, _ = self.fixture(Path(directory).resolve())
            copytree = harness.shutil.copytree
            def corrupt(*args, **kwargs):
                result = copytree(*args, **kwargs)
                managed = Path(result) / 'objects/file'
                if managed.is_file(): managed.write_bytes(b'changed')
                return result
            with patch.object(harness.shutil, 'copytree', side_effect=corrupt):
                with self.assertRaisesRegex(ValueError, 'copy verification'): harness.restored_seed(source, destination)
            self.assertEqual(list(destination.iterdir()), [])

    def test_existing_path_checks_still_apply(self):
        with test_directory() as directory:
            source, destination, receipt = self.fixture(Path(directory).resolve())
            with closing(sqlite3.connect(source / 'checklist.sqlite')) as db, db:
                db.create_collation('checklist_storage_v2', lambda a, b: (a.encode() > b.encode()) - (a.encode() < b.encode()))
                db.execute('INSERT INTO records VALUES (?,?,?,?,?)', ('bad', None, 'attachment', 1, json.dumps(attachment('objects/../escape'))))
            receipt['database_sha256'] = harness.sha(source / 'checklist.sqlite')
            (source / 'restore-receipt.json').write_text(json.dumps(receipt))
            with self.assertRaisesRegex(ValueError, 'malformed root-relative'): harness.restored_seed(source, destination)

    def test_same_slot_replacement_verifies_copy_before_destroy(self):
        with test_directory() as directory, patch.object(harness, 'BASE', Path(directory).resolve() / 'slots'):
            base = Path(directory).resolve();p = harness.checked(4);p['data'].mkdir(parents=True)
            source, _, receipt = self.fixture(p['data'])
            original = harness.restored_inventory(source)
            harness.save(p, {'slot': 4, 'build_id': 'old'})
            stage = base / 'stage';info = stage / 'Checklist.app/Contents/Info.plist';info.parent.mkdir(parents=True)
            info.write_bytes(plistlib.dumps({'CFBundleExecutable': 'ChecklistApp'}))
            selected = {'build_id': 'fixture', 'source_fingerprint': 'b' * 64, 'signing_profile': 'ad-hoc'}
            retired = base / 'retired'
            def destroy(slot):
                prepared = list(harness.BASE.glob('.restored-seed-*/data'))
                self.assertEqual(len(prepared), 1)
                self.assertEqual(harness.restored_inventory(prepared[0]), original)
                slot['folder'].rename(retired)
            def run(command):
                if command[0] == 'ditto': harness.shutil.copytree(command[1], command[2])
                return subprocess.CompletedProcess(command, 0, '', '')
            args = SimpleNamespace(slot=4, seed='restored:' + str(source), replace=True, session_id='fixture-session')
            # Marking is covered by the clean_scratch tests; a TMPDIR inside a session
            # scratchpad must not decide this copy-before-destroy case (CL-276 review).
            with patch.dict(os.environ, {'CODEX_THREAD_ID': '', 'CLAUDE_SESSION_ID': '', 'CLAUDE_CODE_SESSION_ID': '', 'CHECKLIST_SESSION_ID': ''}), patch.object(harness, 'stopped'), patch.object(harness, 'stage_selection', return_value=(stage, selected)), patch.object(harness, 'require_managed_path_support', return_value=4), patch.object(harness, 'sign_identity', return_value='-'), patch.object(harness, 'signing_teams'), patch.object(harness, 'destroy', side_effect=destroy), patch.object(harness, 'run', side_effect=run), patch.object(harness, 'mark_qualification'):
                harness.create(args, p)
            seed = harness.load(p)['seed']
            self.assertEqual(seed['kind'], 'restored')
            self.assertEqual(seed['before_start']['identity']['incarnation'], receipt['incarnation'])
            self.assertEqual(harness.restored_inventory(p['data']), original)
            self.assertEqual(harness.restored_inventory(retired / 'data' / 'restore' / source.name), original)
            self.assertEqual(list(harness.BASE.glob('.restored-seed-*')), [])

    def test_refused_restore_preserves_existing_slot(self):
        with test_directory() as directory, patch.object(harness, 'BASE', Path(directory).resolve() / 'slots'):
            base = Path(directory).resolve();p = harness.checked(4);p['folder'].mkdir(parents=True)
            harness.save(p, {'slot': 4, 'build_id': 'old'})
            selected = {'source_fingerprint': 'b' * 64}
            args = SimpleNamespace(slot=4, seed='restored:' + str(base / 'not-restored'), replace=True, session_id='fixture-session')
            with patch.dict(os.environ, {'CODEX_THREAD_ID': '', 'CLAUDE_SESSION_ID': '', 'CLAUDE_CODE_SESSION_ID': '', 'CHECKLIST_SESSION_ID': ''}), patch.object(harness, 'stopped'), patch.object(harness, 'stage_selection', return_value=(base, selected)), patch.object(harness, 'require_managed_path_support', return_value=4), patch.object(harness, 'sign_identity', return_value='-'), patch.object(harness, 'destroy') as destroy, patch.object(harness, 'run') as run:
                with self.assertRaises(ValueError): harness.create(args, p)
                destroy.assert_not_called();run.assert_not_called()
            self.assertEqual(harness.load(p)['build_id'], 'old')


class SeedIsolationTests(unittest.TestCase):
    fixture = SnapshotLogicTests.fixture

    def test_pending_deletion_receipt_origin_stored_path_seeds_without_rewriting(self):
        record = {'id': '00000000-0000-0000-0000-000000000452', 'kind': 'ticket_object_delete',
                  'cause': 'task_purge', 'state': 'pending', 'objects': [
                      {'stored_path': '/owned/source/objects/file', 'relative_path': 'objects/file',
                       'kind': 'file', 'state': 'pending', 'sha256': 'a' * 64, 'size': 7}]}
        with test_directory() as directory:
            source, destination, manifest = self.fixture(Path(directory).resolve(), 3, [('storage_job', record)])
            seed = harness.snapshot_seed(source, destination)
            self.assertEqual(seed['path_inspection']['receipt_origin_absolute'], 1)
            self.assertEqual(harness.sha(source / 'database.sqlite'), manifest['databaseSHA256'])
            self.assertEqual(harness.sha(destination / 'checklist.sqlite'), manifest['databaseSHA256'])
            # Startup repeats the policy against the published copy, including its WAL.
            counts = harness.require_local_paths(destination / 'checklist.sqlite', destination,
                                                  immutable=False, source_root='/owned/source')
            self.assertEqual(counts['receipt_origin_absolute'], 1)

    def test_deletion_receipt_stored_path_exception_has_exact_record_scope(self):
        for kind, body in [
                ('task', {'kind': 'ticket_object_delete', 'objects': [{'stored_path': '/owned/source/objects/file'}]}),
                ('storage_job', {'kind': 'attachment_import', 'objects': [{'stored_path': '/owned/source/objects/file'}]}),
                ('storage_job', {'kind': 'ticket_object_delete', 'nested': {'objects': [{'stored_path': '/owned/source/objects/file'}]}})]:
            with self.subTest(kind=kind, body=body), test_directory() as directory:
                with self.assertRaises(ValueError):
                    self.inspect(Path(directory).resolve(), [(kind, dict(body, id='00000000-0000-0000-0000-000000000452'))], '/owned/source')

    def test_deletion_receipt_paths_keep_url_traversal_family_and_root_refusals(self):
        for value in ['file:///owned/source/objects/file', '../objects/file', 'objects/../file',
                      '/owned/source/objects/../file', '/owned/source/other/file',
                      '/owned/source/objects//file',
                      str(harness.paths(4)['data'] / 'objects/file')]:
            with self.subTest(value=value), test_directory() as directory:
                record = {'id': '00000000-0000-0000-0000-000000000452', 'kind': 'ticket_object_delete',
                          'objects': [{'stored_path': value}]}
                with self.assertRaises(ValueError) as raised:
                    self.inspect(Path(directory).resolve(), [('storage_job', record)], '/owned/source')
                self.assertNotIn(value, str(raised.exception))
        # An external original is retained history, never a source-file fallback.
        with test_directory() as directory:
            result = self.inspect(Path(directory).resolve(), [('storage_job', {
                'id': 'receipt', 'kind': 'ticket_object_delete', 'objects': [
                    {'stored_path': '/outside/external-original.txt', 'kind': 'file',
                     'state': 'retained', 'reasons': ['external_original']}]})], '/owned/source')
            self.assertEqual(result['receipt_unavailable_absolute'], 1)

    def test_deletion_receipt_paths_refuse_local_copy_symlinks_and_unsafe_trash(self):
        for immutable in [True, False]:
            with self.subTest(immutable=immutable), test_directory() as directory:
                base = Path(directory).resolve();copy = base / '.seed-data';copy.mkdir()
                (copy / 'objects').symlink_to(base / 'outside')
                database = copy / 'checklist.sqlite'
                store_fixture(database, 3, [('storage_job', {'id': 'receipt', 'kind': 'ticket_object_delete',
                    'objects': [{'stored_path': '/owned/source/objects/file'}]})])
                with self.assertRaisesRegex(ValueError, 'symlink'):
                    harness.require_local_paths(database, base / 'data', immutable=immutable, source_root='/owned/source')
        for body in [{'objects': [{'trash_path': 'file:///outside/trash/file'}]}, {'media_trash_directory': '/outside/../trash'},
                     {'media_trash_directory': str(harness.LIVE / 'objects/trash')},
                     {'objects': [{'trash_path': str(harness.paths(4)['data'] / 'objects/file')}]}]:
            with self.subTest(body=body), test_directory() as directory:
                with self.assertRaises(ValueError):
                    self.inspect(Path(directory).resolve(), [('storage_job', dict(body, id='receipt', kind='ticket_object_delete'))], '/owned/source')

    def test_copied_legacy_and_bound_trash_destinations_are_data_with_a_new_executor(self):
        for binding in [None, '/owned/source']:
            with self.subTest(binding=binding), test_directory() as directory:
                record = {'id': 'receipt', 'kind': 'ticket_object_delete', 'state': 'pending',
                          'media_trash_directory': '/outside/Trash/retained',
                          'objects': [{'trash_path': '/outside/Trash/retained/file', 'relative_path': 'objects/file'}]}
                if binding is not None: record['media_trash_source_root'] = binding
                result = self.inspect(Path(directory).resolve(), [('storage_job', record)], '/owned/source')
                self.assertEqual(result['receipt_nonlocal_trash_absolute'], 2)

    def test_receipt_trash_inspection_never_opens_foreign_file_leaf(self):
        with test_directory() as directory:
            base = Path(directory).resolve();outside = base / 'foreign-trash';outside.mkdir()
            leaf = outside / 'sentinel';leaf.write_bytes(b'foreign bytes must not be opened')
            original_open = os.open;opened = []
            def guarded_open(path, *args, **kwargs):
                opened.append(str(path))
                self.assertNotEqual(str(path), str(leaf), 'An inert foreign Trash file must never be opened')
                return original_open(path, *args, **kwargs)
            record = {'id': 'receipt', 'kind': 'ticket_object_delete', 'state': 'pending',
                      'media_trash_directory': str(outside), 'objects': [{'trash_path': str(leaf)}]}
            with patch.object(harness.os, 'open', side_effect=guarded_open):
                result = self.inspect(base, [('storage_job', record)], '/owned/source')
            self.assertEqual(result['receipt_nonlocal_trash_absolute'], 2)
            self.assertNotIn(str(leaf), opened)
        with test_directory() as directory:
            base = Path(directory).resolve();alias = base / 'trash-link';alias.symlink_to(base / 'outside')
            with self.assertRaisesRegex(ValueError, 'symlink'):
                self.inspect(base, [('storage_job', {'id': 'receipt', 'kind': 'ticket_object_delete',
                    'media_trash_directory': str(alias)})], '/owned/source')

    def test_denied_trash_ancestry_is_opaque_only_for_unbound_history(self):
        for code in [errno.EPERM, errno.EACCES, errno.EIO]:
            for binding in [None, 'foreign', 'current']:
                with self.subTest(code=code, binding=binding), test_directory() as directory:
                    base = Path(directory).resolve(); outside = base / 'foreign-trash';outside.mkdir()
                    record = {'id': 'receipt', 'kind': 'ticket_object_delete', 'state': 'pending',
                              'media_trash_directory': str(outside), 'objects': [{'trash_path': str(outside / 'file')}]}
                    if binding is not None: record['media_trash_source_root'] = str(base / 'data') if binding == 'current' else '/owned/source'
                    original = harness._canonical_path
                    def denied(path):
                        if Path(path) == outside or Path(path) == outside.parent:
                            raise OSError(code, 'private pathname must not escape')
                        return original(path)
                    with patch.object(harness, '_canonical_path', side_effect=denied):
                        if code in [errno.EPERM, errno.EACCES] and binding != 'current':
                            result = self.inspect(base, [('storage_job', record)], '/owned/source')
                            self.assertEqual(result['receipt_opaque_trash_absolute'], 2)
                            self.assertEqual(result['receipt_nonlocal_trash_absolute'], 2)
                        else:
                            with self.assertRaises(ValueError) as raised:
                                self.inspect(base, [('storage_job', record)], '/owned/source')
                            self.assertNotIn('private pathname', str(raised.exception))

    def test_opaque_trash_keeps_lexical_root_and_reachable_symlink_refusals(self):
        for root in [harness.LIVE, harness.paths(4)['data']]:
            with self.subTest(root=root), test_directory() as directory:
                base = Path(directory).resolve()
                with patch.object(harness, '_canonical_path', side_effect=PermissionError(errno.EPERM, 'denied')):
                    with self.assertRaisesRegex(ValueError, 'different Checklist'):
                        self.inspect(base, [('storage_job', {'id': 'receipt', 'kind': 'ticket_object_delete',
                            'media_trash_directory': str(root / 'hidden')})], '/owned/source')
        with test_directory() as directory:
            base = Path(directory).resolve();outside=base/'foreign';outside.mkdir()
            alias=base/'trash-parent';alias.symlink_to(outside)
            with self.assertRaisesRegex(ValueError, 'symlink'):
                self.inspect(base, [('storage_job', {'id': 'receipt', 'kind': 'ticket_object_delete',
                    'media_trash_directory': str(alias/'hidden')})], '/owned/source')

    def test_refusal_diagnostics_redact_invalid_kind_and_malformed_receipt_enums(self):
        for kind in [{'body': 'private note'}, ['private note'], '/private/name', 'private note']:
            with self.subTest(kind=kind), test_directory() as directory:
                with self.assertRaises(ValueError) as raised:
                    self.inspect(Path(directory).resolve(), [('storage_job', {
                        'id': 'receipt', 'kind': kind, 'objects': [{'stored_path': '/private/name'}]})])
                self.assertIn('<invalid_identifier>', str(raised.exception))
                self.assertNotIn('private', str(raised.exception))
        with test_directory() as directory, self.assertRaises(ValueError):
            self.inspect(Path(directory).resolve(), [('storage_job', {'id': 'receipt', 'kind': 'ticket_object_delete',
                'cause': [], 'state': {}, 'objects': None, 'details': {'path': '/private/name'}})])
        with test_directory() as directory, self.assertRaises(ValueError):
            self.inspect(Path(directory).resolve(), [('storage_job', {'id': 'receipt', 'kind': 'ticket_object_delete',
                'media_trash_directory': str(harness.LIVE), 'objects': [{'stored_path': str(harness.LIVE), 'state': {}}]})])

    def test_seed_refusal_names_structural_record_fields_without_content(self):
        with test_directory() as directory:
            record = {'id': '00000000-0000-0000-0000-000000000452', 'kind': 'unknown_delete',
                      'body': 'private ticket body', 'objects': [{'stored_path': '/owned/source/objects/private-name'}]}
            with self.assertRaises(ValueError) as raised:
                self.inspect(Path(directory).resolve(), [('storage_job', record)], '/owned/source')
            message = str(raised.exception)
            for value in [record['id'], 'storage_job', 'unknown_delete', 'records.data.objects[].stored_path', 'Source path family: objects']:
                self.assertIn(value, message)
            for value in ['private ticket body', 'private-name', '/owned/source']:
                self.assertNotIn(value, message)

    def inspect(self, base, records, source_root=None):
        database = base / 'fixture.sqlite'
        store_fixture(database, 2, records)
        return harness.require_local_paths(database, base / 'data', source_root=source_root)

    def test_traversing_managed_attachment_refuses_snapshot_and_slot_copy_without_rewriting(self):
        for schema in [0, 2, 3]:
            with self.subTest(schema=schema), test_directory() as directory:
                source, destination, _ = self.fixture(Path(directory).resolve(), schema,
                    [('attachment', attachment('../../private/synthetic-outside/file'))])
                before = harness.sha(source / 'database.sqlite')
                with self.assertRaisesRegex(ValueError, 'root-relative managed path.*records.data.path'):
                    harness.snapshot_seed(source, destination)
                self.assertEqual(list(destination.iterdir()), [])
                self.assertEqual(harness.sha(source / 'database.sqlite'), before)
        with test_directory() as directory, patch.object(harness, 'BASE', Path(directory).resolve()):
            source = harness.checked(2);source['data'].mkdir(parents=True)
            store_fixture(source['data'] / 'checklist.sqlite', 2, [('attachment', attachment('../../outside/file'))])
            harness.save(source, {'slot': 2, 'build_id': 'fixture'})
            with patch.object(harness, 'stopped'), self.assertRaisesRegex(ValueError, 'root-relative managed path'):
                harness.slot_seed(source, harness.BASE / 'copy')

    def test_unknown_file_fields_keep_absolute_local_requirement(self):
        fields = ['path', 'preview_path', 'icon_path', 'snapshot_path', 'output_path', 'working_directory',
                  'mcp_executable', 'git_path', 'resolved_path', 'database_path']
        cases = [{field: value} for field in fields for value in ['', 'objects/file', '../file', '/outside/file']]
        cases += [{'root_path': '../file'}, {'paths': ['../file']}, {'additional_paths': ['src/file']},
                  {'path_sha256': {'../file': 'digest'}}]
        for record in cases:
            with self.subTest(record=record), test_directory() as directory:
                with self.assertRaises(ValueError):
                    self.inspect(Path(directory).resolve(), [('fixture', dict(record, id='fixture'))])

    def test_leading_slashes_in_known_free_text_count_as_inert_history(self):
        values = ['/outside/evidence/', '/usr/bin/trash --stopOnError printed success', '/outside/../evidence']
        for value in values:
            records = [('manifest', {'id': 'manifest', 'evidence': {'checks': [{'evidence': value}]}}),
                       ('message', {'id': 'note', 'body': value}),
                       ('task', {'id': 'ticket', 'brief': value}),
                       ('attempt', {'id': 'attempt', 'reason': value}),
                       ('handoff', {'id': 'handoff', 'summary': value})]
            with self.subTest(value=value), test_directory() as directory:
                counts = self.inspect(Path(directory).resolve(), records)
                self.assertEqual(counts['inert_history_path_occurrences'], 5)
                self.assertEqual(sum(counts.values()), 5)
        with test_directory() as directory:
            counts = self.inspect(Path(directory).resolve(), [('message', {'id': 'note', 'body': 'ordinary prose'})])
            self.assertEqual(counts['inert_history_path_occurrences'], 0)

    def test_other_record_text_accepts_leading_slashes(self):
        for value in ['/outside/evidence/', '/usr/bin/trash --stopOnError printed success', '/outside/../evidence', '/outside/evidence']:
            with self.subTest(value=value), test_directory() as directory:
                counts = self.inspect(Path(directory).resolve(), [
                    ('task', {'id': 'task', 'title': value, 'description': value}),
                    ('review', {'id': 'review', 'checks': [{'notes': value}]}),
                    ('fixture', {'id': 'fixture', 'unknown': value, 'evidence': value})])
                self.assertEqual(counts['inert_history_path_occurrences'], 5)

    def test_starter_text_with_leading_slashes_seeds_without_rewriting(self):
        text = '/usr/bin/trash returns exit status 5 on a read-only folder.'
        for kind, fields in [('bug', ['reproduction', 'expected', 'actual']),
                             ('playtest', ['build', 'platform', 'clip'])]:
            with self.subTest(kind=kind), test_directory() as directory:
                source, destination, manifest = self.fixture(Path(directory).resolve(), 3,
                    [('task', {'id': 'task', 'kind': kind, 'starter_fields': dict.fromkeys(fields, text)})])
                seed = harness.snapshot_seed(source, destination)
                self.assertEqual(seed['path_inspection']['inert_history_path_occurrences'], 3)
                self.assertEqual(harness.sha(source / 'database.sqlite'), manifest['databaseSHA256'])
                self.assertEqual(harness.sha(destination / 'checklist.sqlite'), manifest['databaseSHA256'])
                counts = harness.require_local_paths(destination / 'checklist.sqlite', destination, immutable=False)
                self.assertEqual(counts['inert_history_path_occurrences'], 3)

    def test_outside_file_authority_still_refuses_before_seed_copy(self):
        for field in ['path', 'database_path', *sorted(harness.ABSOLUTE_PATH_FIELDS)]:
            with self.subTest(field=field), test_directory() as directory:
                source, destination, manifest = self.fixture(Path(directory).resolve(), 3,
                    [('task', {'id': 'task', 'starter_fields': {'actual': '/usr/bin/trash returned 5'},
                               'details': {field: '/outside/file'}})])
                with self.assertRaisesRegex(ValueError, 'absolute path outside.*records.data.details.' + field):
                    harness.snapshot_seed(source, destination)
                self.assertEqual(list(destination.iterdir()), [])
                self.assertEqual(harness.sha(source / 'database.sqlite'), manifest['databaseSHA256'])

        with test_directory() as directory:
            source, destination, manifest = self.fixture(Path(directory).resolve(), 3,
                [('task', {'id': 'task', 'starter_fields': {'actual': '/usr/bin/trash returned 5'}}),
                 ('attachment', attachment(harness.LIVE / 'objects/outside'))])
            with self.assertRaisesRegex(ValueError, 'different Checklist data root.*records.data.path'):
                harness.snapshot_seed(source, destination)
            self.assertEqual(list(destination.iterdir()), [])
            self.assertEqual(harness.sha(source / 'database.sqlite'), manifest['databaseSHA256'])

    def test_declared_file_scope_paths_use_project_binding_checks(self):
        with test_directory() as directory:
            base = Path(directory).resolve();live = base / 'Checklist';live.mkdir();slots = base / 'slots'
            with patch.object(harness, 'LIVE', live), patch.object(harness, 'DEFAULT_LIVE', live), patch.object(harness, 'BASE', slots):
                counts = self.inspect(base, [('attempt', {'id': 'attempt', 'file_scopes': [
                    {'path': str(base / 'project/file'), 'declared_path': str(base / 'project/file'), 'access': 'read'}]})])
                self.assertEqual(counts['external_project_path_occurrences'], 2)
                for value in [str(live / 'objects/file'), str(slots / 'slot-2/data/file'), str(base), '../file',
                              str(base / 'project/../file'), 'FiLe:///outside/file']:
                    database = base / ('bad-' + str(len(list(base.glob('bad-*')))) + '.sqlite')
                    store_fixture(database, 3, [('attempt', {'id': 'attempt', 'file_scopes': [{'declared_path': value}]})])
                    with self.subTest(value=value), self.assertRaises(ValueError):
                        harness.require_local_paths(database, base / 'data')

    def test_media_intake_source_paths_are_external_references(self):
        # CL-424: intake rows keep each worker-selected source file; the seed counts it and never opens it.
        with test_directory() as directory:
            base = Path(directory).resolve();live = base / 'Checklist';live.mkdir();slots = base / 'slots'
            with patch.object(harness, 'LIVE', live), patch.object(harness, 'DEFAULT_LIVE', live), patch.object(harness, 'BASE', slots):
                source = str(base / 'project/takes/walk-n.mp4')
                counts = self.inspect(base, [('media_intake_row', {'id': 'row', 'path': source, 'stem': 'walk-n'}),
                                             ('media_intake', {'id': 'intake', 'sources': [{'path': source}]}),
                                             ('media_intake_plan', {'id': 'plan', 'rows': [{'path': source, 'stem': 'walk-n'}]})])
                self.assertEqual(counts['external_project_path_occurrences'], 3)
                for value in [str(live / 'objects/file'), 'FiLe:///outside/file', '../file']:
                    database = base / ('bad-' + str(len(list(base.glob('bad-*')))) + '.sqlite')
                    store_fixture(database, 3, [('media_intake_row', {'id': 'row', 'path': value})])
                    with self.subTest(value=value), self.assertRaises(ValueError):
                        harness.require_local_paths(database, base / 'data')
                # Other record kinds keep the strict rule, and a refusal names the record kind, never the value.
                database = base / 'strict.sqlite'
                store_fixture(database, 3, [('task', {'id': 'task', 'details': {'path': '/outside/file'}})])
                with self.assertRaisesRegex(ValueError, r'records\.data\.details\.path.*Record kind: task\.') as raised:
                    harness.require_local_paths(database, base / 'data')
                self.assertNotIn('/outside/file', str(raised.exception))

    def test_media_values_named_path_are_text(self):
        # CL-425: a person's media field, item metadata or intake column named "path" is text.
        with test_directory() as directory:
            base = Path(directory).resolve();live = base / 'Checklist';live.mkdir();slots = base / 'slots'
            with patch.object(harness, 'LIVE', live), patch.object(harness, 'DEFAULT_LIVE', live), patch.object(harness, 'BASE', slots):
                counts = self.inspect(base, [
                    ('media_item', {'id': 'item', 'metadata': {'path': '/Volumes/Art/takes/walk', 'direction': 'N'}}),
                    ('media_intake_row', {'id': 'row', 'path': str(base / 'project/walk.mp4'), 'columns': {'path': 'walk/north'}}),
                    ('media_intake_plan', {'id': 'plan', 'rows': [{'path': str(base / 'project/walk.mp4'), 'columns': {'path': '../walk'}}]})])
                self.assertEqual(counts['external_project_path_occurrences'], 2)
                # A real file field keeps its rule: an intake source path into the live root still refuses.
                database = base / 'bad.sqlite'
                store_fixture(database, 3, [('media_intake_row', {'id': 'row', 'path': str(live / 'objects/file'), 'columns': {'path': 'x'}})])
                with self.assertRaises(ValueError):
                    harness.require_local_paths(database, base / 'data')

    def test_retained_recovery_references_are_inert_not_file_authority(self):
        values = ['/outside/evidence/', '/usr/bin/trash --stopOnError printed success', '/outside/../evidence']
        for kind in ['attempt', 'source_execution']:
            with self.subTest(kind=kind), test_directory() as directory:
                counts = self.inspect(Path(directory).resolve(), [(kind, {'id': 'record',
                    'file_state_refs': values, 'stop_observation_refs': values})])
                self.assertEqual(counts['inert_history_path_occurrences'], 6)
        with test_directory() as directory:
            counts = self.inspect(Path(directory).resolve(), [('fixture', {'id': 'record', 'file_state_refs': ['/outside/file']})])
            self.assertEqual(counts['inert_history_path_occurrences'], 1)
        for kind in ['attempt', 'source_execution']:
            with self.subTest(kind=kind), test_directory() as directory:
                with self.assertRaises(ValueError):
                    self.inspect(Path(directory).resolve(), [(kind, {'id': 'record', 'file_state_refs': ['FiLe:///outside/file']})])

    def test_human_command_directory_is_instruction_text_with_file_url_refusals(self):
        for value in ['/outside/evidence/', '/usr/bin/trash --stopOnError printed success', '/outside/../evidence']:
            with self.subTest(value=value), test_directory() as directory:
                counts = self.inspect(Path(directory).resolve(), [('request', {'id': 'request',
                    'command': {'working_directory': value}})])
                self.assertEqual(counts['inert_history_path_occurrences'], 1)
        for value in ['FiLe:///outside/file', 'Quoted file:///outside/file']:
            with self.subTest(value=value), test_directory() as directory:
                with self.assertRaisesRegex(ValueError, 'stored file URL'):
                    self.inspect(Path(directory).resolve(), [('request', {'id': 'request',
                        'command': {'working_directory': value}})])
        with test_directory() as directory:
            with self.assertRaises(ValueError):
                self.inspect(Path(directory).resolve(), [('source_execution', {'id': 'execution',
                    'working_directory': '/outside/evidence/'})])

    def test_free_text_policy_does_not_hide_nested_path_fields(self):
        cases = [{'evidence': {'artifact_refs': [{'evidence': '/quoted/evidence/', 'path': '/outside/file'}]}},
                 {'body': {'path': '/outside/file'}},
                 {'brief': {'root_path': str(harness.LIVE / 'objects/file')}},
                 {'summary': {'path': 'objects/file', 'mode': 'managed'}}]
        for record in cases[:-1]:
            with self.subTest(record=record), test_directory() as directory:
                with self.assertRaises(ValueError):
                    self.inspect(Path(directory).resolve(), [('manifest', dict(record, id='manifest'))])
        with test_directory() as directory:
            counts = self.inspect(Path(directory).resolve(), [('manifest', dict(cases[-1], id='manifest'))])
            self.assertEqual(counts['managed_relative'], 1)
            self.assertEqual(counts['inert_history_path_occurrences'], 0)

    def test_relative_managed_families_capture_names_and_instruction_refs_are_allowed(self):
        capture = {'id': 'capture', 'snapshot_path': 'source-captures/project/capture/source',
                   'files': [{'path': 'src/file.swift', 'kind': 'file'},
                             {'path': 'links/file', 'kind': 'symlink', 'target': '../src/file.swift'}],
                   'git_path': '/usr/bin/git'}
        records = [('attachment', dict(attachment('objects/project/file'), preview_path='objects/project/preview')),
                   ('project', {'id': 'project', 'icon_path': 'icons/project.png'}),
                   ('source_capture', capture),
                   ('manifest', {'id': 'manifest', 'evidence': {'source_capture': dict(capture, id='capture-copy')}}),
                   ('source_execution', {'id': 'execution', 'output_path': 'source-executions/execution/output.log',
                                         'working_directory': 'source-captures/project/capture/source'}),
                   ('storage_job', {'id': 'job', 'object_relative_path': 'objects/new', 'relative_path': 'objects/old',
                                    'objects': [{'representation': 'original', 'stage': 'staging/import/new', 'final': 'objects/new'}]}),
                   ('review', {'id': 'review', 'review_assessment': {
                       'contract': {'project_instruction_refs': [{'path': 'AGENTS.md', 'resolved_path': 'docs/AGENTS.md',
                           'link_chain': [{'path': 'AGENTS.md', 'target': 'docs/AGENTS.md', 'sha256': 'hash'}]}]},
                       'instruction_coverage': [{'path': 'AGENTS.md'}]}})]
        with test_directory() as directory:
            counts = self.inspect(Path(directory).resolve(), records)
            self.assertEqual(counts['managed_relative'], 11)
            self.assertEqual(counts['capture_git_provenance'], 2)
            self.assertEqual(counts['managed_origin_absolute'], 0)
            self.assertGreater(counts['relative_capture_paths'], 8)

    def test_managed_relative_paths_keep_family_traversal_and_nul_refusals(self):
        for value in ['icons/file', 'objects/../file', 'objects//file', 'objects/./file', 'objects/file\0bad', 'objects']:
            with self.subTest(value=value), test_directory() as directory:
                with self.assertRaises(ValueError):
                    self.inspect(Path(directory).resolve(), [('attachment', attachment(value))])
        with test_directory() as directory:
            with self.assertRaisesRegex(ValueError, 'wrong family'):
                self.inspect(Path(directory).resolve(), [('attachment', attachment('/owned/source/icons/file'))], '/owned/source')

    def test_whole_external_file_urls_are_refused_in_text_history_and_json_dictionary_keys(self):
        for value in ['file:///outside/file', 'FILE:///outside/file', 'FiLe:///outside/file', ' \tfile:///outside/file\n']:
            for table in ['records', 'commands', 'events']:
                with self.subTest(value=value, table=table), test_directory() as directory:
                    base = Path(directory).resolve();database = base / 'fixture.sqlite'
                    store_fixture(database, 2, [('ticket', {'id': 'ticket', 'body': value})] if table == 'records' else [])
                    if table != 'records':
                        with closing(sqlite3.connect(database)) as db, db:
                            db.create_collation('checklist_storage_v2', lambda a, b: (a.encode() > b.encode()) - (a.encode() < b.encode()))
                            if table == 'commands': db.execute('INSERT INTO commands VALUES (?,?,?,?)', ('fixture', 'command', 'digest', json.dumps({value: 'text'})))
                            else: db.execute('INSERT INTO events(id,actor,kind,occurred_at,data) VALUES (?,?,?,?,?)', ('event', 'fixture', 'fixture', 'now', json.dumps({'text': value})))
                    with self.assertRaisesRegex(ValueError, 'absolute path outside'): harness.require_local_paths(database, base / 'data')
        with test_directory() as directory:
            self.inspect(Path(directory).resolve(), [('ticket', {'id': 'ticket', 'body': 'Explain ../ and ../../src; do not open them.', 'stage': 'acknowledged'})])

    def test_file_urls_in_every_path_rule_still_refuse(self):
        for scheme in ['file', 'FILE', 'FiLe']:
            for value in [scheme + ':///outside/file', 'Error mentions ' + scheme + ':///outside/file']:
                cases = [('fixture', {field: [value] if field in harness.PATH_LIST_FIELDS else value})
                         for field in harness.PATH_FIELDS | harness.PATH_LIST_FIELDS]
                cases += [('attachment', dict(attachment(value))),
                          ('capture_bindings', {'stored': value}),
                          ('fixture', {'objects': [{'representation': 'original', 'stage': value, 'final': 'objects/file'}]}),
                          ('fixture', {'file_scopes': [{'path': value}]}),
                          ('source_capture', {'source_root': '/project', 'additional_paths': [value]}),
                          ('source_capture', {'files': [{'path': value}]}),
                          ('source_capture', {'files': [{'kind': 'symlink', 'path': 'dir/link', 'target': value}]}),
                          ('source_capture', {'git_path': value})]
                for kind, record in cases:
                    with self.subTest(kind=kind, record=record), test_directory() as directory:
                        with self.assertRaisesRegex(ValueError, 'stored file URL'):
                            self.inspect(Path(directory).resolve(), [(kind, dict(record, id='fixture'))])

    def test_whole_local_file_urls_decode_and_keep_slot_containment(self):
        for scheme in ['file', 'FILE', 'FiLe']:
            with self.subTest(scheme=scheme), test_directory() as directory:
                base = Path(directory).resolve();destination = base / 'data'
                url = (destination / 'objects/caf\u00e9 file').as_uri().replace('file:', scheme + ':', 1)
                counts = self.inspect(base, [('message', {'id': 'note', 'body': ' \t' + url + '\n'})])
                self.assertEqual(counts['inert_history_path_occurrences'], 0)
        with test_directory() as directory:
            base = Path(directory).resolve();destination = base / 'data';destination.mkdir()
            # The inspected copy lives at database.parent, before publication at destination.
            (base / 'alias').symlink_to(base / 'outside')
            bad = [(destination / 'alias/file').as_uri(),
                   destination.as_uri() + '/%2e%2e/outside', destination.as_uri() + '/objects%2f..%2ffile',
                   destination.as_uri() + '/objects/file%00', 'file:objects/file', 'file://other-host' + str(destination / 'file'),
                   destination.as_uri() + '/bad%xx', destination.as_uri() + '/bad%ff',
                   destination.as_uri() + '/file?query', destination.as_uri() + '/file#fragment',
                   (base / 'slot-3/data/file').as_uri(), (harness.LIVE / 'objects/file').as_uri()]
            for number, value in enumerate(bad):
                database = base / f'bad-{number}.sqlite';store_fixture(database, 3, [('fixture', {'id': 'fixture', 'unknown': value})])
                with self.subTest(value=value), self.assertRaises(ValueError): harness.require_local_paths(database, destination)

    def test_path_field_file_urls_still_refuse_in_inert_history(self):
        for table in ['commands', 'events']:
            with self.subTest(table=table), test_directory() as directory:
                base = Path(directory).resolve();database = base / 'fixture.sqlite';store_fixture(database, 3)
                payload = json.dumps({'path': 'Error contains FiLe:///outside/file'})
                with closing(sqlite3.connect(database)) as db, db:
                    db.create_collation('checklist_storage_v2', lambda a, b: (a.encode() > b.encode()) - (a.encode() < b.encode()))
                    if table == 'commands': db.execute('INSERT INTO commands VALUES (?,?,?,?)', ('fixture', 'command', 'digest', payload))
                    else: db.execute('INSERT INTO events(id,actor,kind,occurred_at,data) VALUES (?,?,?,?,?)', ('event', 'fixture', 'fixture', 'now', payload))
                with self.assertRaisesRegex(ValueError, 'stored file URL'): harness.require_local_paths(database, base / 'data')

    def test_create_schema_three_snapshot_with_quoted_file_urls_counts_leaf_text(self):
        # Message and review shapes from Communication.swift / Work.swift, in currentSQL tables.
        lower = 'The operation failed: NSURL=file:///Volumes/x/project/file; no file was opened.'
        upper = 'The review quotes FILE:///Volumes/x/project/file as error text.'
        records = [('message', {'id': 'note', 'project_id': 'project', 'task_id': 'ticket', 'body': lower,
                               'kind': 'note', 'origin': 'agent', 'author': 'agent:fixture', 'author_display': 'Fixture',
                               'author_session_id': 'session', 'requires_action': False, 'addressed': False,
                               'revision': 1, 'created_at': '2026-10-21T00:00:00Z'}),
                   ('review', {'id': 'review', 'project_id': 'project', 'task_id': 'ticket', 'manifest_id': 'manifest',
                               'review_request_id': 'request', 'gate': 'agent_review', 'verdict': 'pass',
                               'checks': [{'label': 'Observed error', 'result': 'pass', 'notes': upper}],
                               'findings': [], 'finding_resolutions': [], 'actor': 'agent:reviewer',
                               'actor_display': 'Reviewer', 'revision': 1, 'created_at': '2026-10-21T00:00:00Z'}),
                   ('task', {'id': 'ticket', 'project_id': 'project', 'title': 'Investigate FiLe:///Volumes/x/file error'}),
                   ('manifest', {'id': 'manifest', 'evidence': {'checks': [
                       {'evidence': '/outside/evidence/'},
                       {'evidence': '/usr/bin/trash --stopOnError printed success'},
                       {'evidence': '/outside/../evidence'}]}})]
        with test_directory() as directory, patch.object(harness, 'BASE', Path(directory).resolve() / 'slots'):
            base = Path(directory).resolve();source, _, manifest = self.fixture(base, 3, records)
            with closing(sqlite3.connect(source / 'database.sqlite')) as db, db:
                db.create_collation('checklist_storage_v2', lambda a, b: (a.encode() > b.encode()) - (a.encode() < b.encode()))
                db.execute('INSERT INTO commands VALUES (?,?,?,?)', ('fixture', 'command', 'digest', json.dumps({'message': lower})))
                db.execute('INSERT INTO events(id,actor,kind,occurred_at,data) VALUES (?,?,?,?,?)', ('event', 'fixture', 'fixture', 'now', json.dumps({'details': upper})))
                db.execute('INSERT INTO metadata VALUES (?,?)', ('preupgrade_snapshot', json.dumps({'note': upper})))
            manifest.update(databaseSHA256=harness.sha(source / 'database.sqlite'), databaseSize=(source / 'database.sqlite').stat().st_size)
            (source / 'manifest.json').write_text(json.dumps(manifest))
            stage = base / 'stage';info = stage / 'Checklist.app/Contents/Info.plist';info.parent.mkdir(parents=True)
            info.write_bytes(plistlib.dumps({'CFBundleExecutable': 'ChecklistApp', 'CFBundleVersion': '101'}))
            selected = {'build_id': 'fixture', 'source_fingerprint': 'b' * 64, 'signing_profile': 'ad-hoc'}
            def run(command):
                if command[0] == 'ditto': harness.shutil.copytree(command[1], command[2])
                return subprocess.CompletedProcess(command, 0, '', '')
            with patch.dict(os.environ, {'CODEX_THREAD_ID': 'slot-fixture', 'CLAUDE_SESSION_ID': '', 'CLAUDE_CODE_SESSION_ID': '', 'CHECKLIST_SESSION_ID': ''}), patch.object(sys, 'argv', ['test_instances.py', 'create', '--slot', '4', '--stage', str(stage), '--seed', 'backup:' + str(source)]), patch.object(harness, 'stopped'), patch.object(harness, 'stage_selection', return_value=(stage, selected)), patch.object(harness, 'require_managed_path_support', return_value=4), patch.object(harness, 'sign_identity', return_value='-'), patch.object(harness, 'signing_teams'), patch.object(harness, 'run', side_effect=run):
                harness.main()
            p = harness.checked(4);created = harness.load(p)
            self.assertEqual(created['mode'], 'stopped')
            self.assertEqual(created['seed']['kind'], 'backup')
            # The stage's schema (4) reaches the seed: this schema-3 backup migrates at first start.
            self.assertFalse(created['seed']['current_schema_no_migration'])
            self.assertEqual(created['seed']['path_inspection']['inert_history_path_occurrences'], 8)
            self.assertEqual(created['seed']['path_inspection']['inert_metadata_path_occurrences'], 1)
            self.assertTrue(p['bundle'].is_dir())
            self.assertEqual(harness.sha(p['data'] / 'checklist.sqlite'), manifest['databaseSHA256'])
            self.assertEqual(harness.sha(source / 'database.sqlite'), manifest['databaseSHA256'])

    def test_schema_zero_two_and_three_seeds_preserve_database_bytes(self):
        for schema in [0, 2, 3]:
            with self.subTest(schema=schema), test_directory() as directory:
                value = 'objects/file' if schema == 3 else '/owned/source/objects/file'
                source, destination, _ = self.fixture(Path(directory).resolve(), schema, [('attachment', attachment(value))])
                before = harness.sha(source / 'database.sqlite')
                seed = harness.snapshot_seed(source, destination)
                self.assertEqual(harness.sha(destination / 'checklist.sqlite'), before)
                self.assertEqual(harness.sha(source / 'database.sqlite'), before)
                category = 'managed_relative' if schema == 3 else 'managed_origin_absolute'
                self.assertEqual(seed['path_inspection'][category], 1)
                if schema:
                    self.assertEqual(json.loads((destination / 'checklist-store.identity.json').read_text())['schema_revision'], schema)

    def test_only_verified_origin_managed_paths_can_name_a_checklist_root(self):
        with test_directory() as directory:
            base = Path(directory).resolve();live = base / 'Checklist';slots = base / 'Checklist Test Instances'
            destination = slots / 'slot-1/data';origin = slots / 'slot-2/data'
            with patch.object(harness, 'LIVE', live), patch.object(harness, 'DEFAULT_LIVE', live), patch.object(harness, 'BASE', slots):
                for number, (path, source_root, allowed) in enumerate([
                    (live / 'objects/file', live, True), (origin / 'objects/file', origin, True),
                    (live / 'objects/file', origin, False), (origin / 'objects/file', live, False),
                    (slots / 'arbitrary/objects/file', live, False), (live / 'icons/file', live, False)]):
                    database = base / f'fixture-{number}.sqlite';store_fixture(database, 2, [('attachment', attachment(path))])
                    if allowed:
                        result = harness.require_local_paths(database, destination, source_root=source_root)
                        self.assertEqual(result['managed_origin_absolute'], 1)
                    else:
                        with self.assertRaises(ValueError): harness.require_local_paths(database, destination, source_root=source_root)

    def test_source_build_cache_descriptors_in_seed_and_start_inspection(self):
        # CL-193 persists retained cache directories and cleanup file descriptors.
        # Start uses the same inspection with immutable=False to include the WAL.
        for immutable in [True, False]:
            with self.subTest(immutable=immutable), test_directory() as directory:
                base = Path(directory).resolve();slots = base / 'slots';live = base / 'live'
                destination = slots / 'slot-1/data';destination.mkdir(parents=True)
                cache = 'source-build-cache/' + 'a' * 64
                for number, value in enumerate([cache, cache + '/debug/output', str(destination / cache)]):
                    database = destination / f'accepted-{number}.sqlite'
                    record = {'id': 'cleanup', 'objects': [{'relative_path': value,
                              'stored_path': value, 'representation': 'source_build_cache',
                              'kind': 'directory' if number != 1 else 'file', 'state': 'retained'}]}
                    store_fixture(database, 3, [('storage_job', record)])
                    before = harness.sha(database)
                    with patch.object(harness, 'LIVE', live), patch.object(harness, 'DEFAULT_LIVE', live), patch.object(harness, 'BASE', slots):
                        counts = harness.require_local_paths(database, destination, immutable=immutable)
                    category = 'managed_local_absolute' if number == 2 else 'managed_relative'
                    self.assertEqual(counts[category], 1)
                    self.assertEqual(harness.sha(database), before)
                for number, (value, cause) in enumerate([
                    (str(slots / 'slot-2/data' / cache), 'different Checklist data root'),
                    (cache + '/../outside', 'malformed root-relative managed path')]):
                    database = destination / f'refused-{number}.sqlite'
                    store_fixture(database, 3, [('storage_job', {'id': 'cleanup', 'objects': [{'relative_path': value}]})])
                    with patch.object(harness, 'LIVE', live), patch.object(harness, 'DEFAULT_LIVE', live), patch.object(harness, 'BASE', slots):
                        with self.assertRaisesRegex(ValueError, cause):
                            harness.require_local_paths(database, destination, immutable=immutable)
                # Existing no-follow containment applies to the added family too.
                (destination / 'source-build-cache').symlink_to(base / 'outside')
                database = destination / 'symlink.sqlite'
                store_fixture(database, 3, [('storage_job', {'id': 'cleanup', 'relative_path': cache})])
                with self.assertRaisesRegex(ValueError, 'symlink'):
                    harness.require_local_paths(database, destination, immutable=immutable)

    def test_unproved_outside_managed_descriptor_is_never_inspected(self):
        with test_directory() as directory:
            base = Path(directory).resolve();outside = base / 'outside/objects/file';outside.parent.mkdir(parents=True)
            outside.write_bytes(b'sentinel')
            database = base / 'fixture.sqlite';store_fixture(database, 2, [('attachment', attachment(outside))])
            before = (outside.read_bytes(), outside.stat())
            original_lstat, original_stat = os.lstat, os.stat
            def guard(function):
                def checked(path, *args, **kwargs):
                    self.assertNotEqual(Path(path), outside, str(path))
                    return function(path, *args, **kwargs)
                return checked
            with patch.object(os, 'lstat', side_effect=guard(original_lstat)), patch.object(os, 'stat', side_effect=guard(original_stat)):
                result = harness.require_local_paths(database, base / 'data', source_root='/some/origin')
            self.assertEqual(result['managed_unavailable_absolute'], 1)
            after = (outside.read_bytes(), outside.stat())
            self.assertEqual(before[0], after[0]);self.assertEqual(before[1].st_ino, after[1].st_ino)
            self.assertEqual(before[1].st_mtime_ns, after[1].st_mtime_ns)

    def test_project_bindings_are_counted_and_checklist_roots_are_refused(self):
        with test_directory() as directory:
            base = Path(directory).resolve();live = base / 'Checklist';slots = base / 'Checklist Test Instances';project = base / 'project'
            records = [('project', {'id': 'project', 'root_path': str(project)}),
                       ('session', {'id': 'session', 'workspace': str(project)}),
                       ('session', {'id': 'absent-workspace', 'workspace': ''}),
                       ('attempt', {'id': 'attempt', 'file_scopes': [{'path': str(project / 'README.md'), 'canonical_key': str(project / 'README.md').lower()}]}),
                       ('source_capture', {'id': 'capture', 'source_root': str(project), 'additional_paths': ['extras']}),
                       ('request', {'id': 'request', 'responses': [{'files': [{'paths': [str(project / 'README.md')], 'path_sha256': {str(project / 'README.md'): 'hash'}}]}]})]
            with patch.object(harness, 'LIVE', live), patch.object(harness, 'DEFAULT_LIVE', live), patch.object(harness, 'BASE', slots):
                self.assertEqual(self.inspect(base, records)['external_project_path_occurrences'], 8)
                for number, path in enumerate([live, live / 'objects/file', slots, slots / 'slot-2/data/objects/file', Path(str(live).lower())]):
                    database = base / f'bad-{number}.sqlite';store_fixture(database, 2, [('project', {'id': 'project', 'root_path': str(path)})])
                    with self.assertRaisesRegex(ValueError, 'project reference into a Checklist data root'):
                        harness.require_local_paths(database, slots / 'slot-1/data', source_root=live)
                alias = base / 'alias';alias.symlink_to(live)
                database = base / 'alias.sqlite';store_fixture(database, 2, [('project', {'id': 'project', 'root_path': str(alias)})])
                with self.assertRaisesRegex(ValueError, 'project reference into a Checklist data root'):
                    harness.require_local_paths(database, slots / 'slot-1/data')

    def test_recursive_bindings_refuse_ancestors_and_descendants_of_each_checklist_root(self):
        with test_directory() as directory:
            base = Path(directory).resolve();live = base / 'live';default = base / 'default';slots = base / 'slots'
            for root in [live, default, slots]: root.mkdir()
            records = [lambda value: ('project', {'id': 'project', 'root_path': value}),
                       lambda value: ('source_capture', {'id': 'capture', 'source_root': value}),
                       lambda value: ('session', {'id': 'session', 'workspace': value}),
                       lambda value: ('session', {'id': 'session', 'workspace_path': value}),
                       lambda value: ('attempt', {'id': 'attempt', 'file_scopes': [{'path': value}]}),
                       lambda value: ('attempt', {'id': 'attempt', 'file_scopes': [{'canonical_key': value}]}),
                       lambda value: ('batch', {'id': 'batch', 'members': [{'file_scopes': [{'path': value}]}]}),
                       lambda value: ('fixture', {'id': 'fixture', 'additional_paths': [value]})]
            with patch.object(harness, 'LIVE', live), patch.object(harness, 'DEFAULT_LIVE', default), patch.object(harness, 'BASE', slots):
                for root_number, root in enumerate([live, default, slots]):
                    for value_number, value in enumerate([root.parent, root, root / 'objects/missing']):
                        for number, record in enumerate(records):
                            with self.subTest(root=root, value=value, record=number):
                                database = base / f'overlap-{root_number}-{value_number}-{number}.sqlite'
                                store_fixture(database, 2, [record(str(value))])
                                with self.assertRaisesRegex(ValueError, 'project reference into a Checklist data root'):
                                    harness.require_local_paths(database, slots / 'slot-1/data')

    def test_project_relative_additions_refuse_aliases_to_ancestors_and_descendants(self):
        with test_directory() as directory:
            base = Path(directory).resolve();project = base / 'project';project.mkdir()
            live = base / 'store-parent/Checklist';live.mkdir(parents=True)
            (project / 'alias').symlink_to(live.parent)
            with patch.object(harness, 'LIVE', live):
                for number, value in enumerate(['alias', 'alias/Checklist', 'alias/Checklist/objects/missing']):
                    for nested in [False, True]:
                        with self.subTest(value=value, nested=nested):
                            capture = {'id': 'capture', 'source_root': str(project), 'additional_paths': [value]}
                            record = ('manifest', {'id': 'manifest', 'evidence': {'source_capture': capture}}) if nested else ('source_capture', capture)
                            database = base / f'additional-alias-{number}-{nested}.sqlite';store_fixture(database, 2, [record])
                            with self.assertRaisesRegex(ValueError, 'project reference into a Checklist data root'):
                                harness.require_local_paths(database, base / 'slots/slot-1/data')

    def test_unicode_filesystem_aliases_refuse_roots_and_managed_values(self):
        with test_directory() as directory:
            base = Path(directory).resolve();parent = base / 'Caf\u00e9';live = parent / 'Checklist';live.mkdir(parents=True)
            alias_parent = base / unicodedata.normalize('NFD', parent.name)
            self.assertNotEqual(str(alias_parent).encode(), str(parent).encode())
            # APFS supplies the reviewer's real inode alias. On a normalization-
            # sensitive filesystem, missing suffix comparison still fails closed.
            if alias_parent.exists(): self.assertTrue(alias_parent.samefile(parent))
            slots = base / 'slots'
            with patch.object(harness, 'LIVE', live), patch.object(harness, 'DEFAULT_LIVE', live), patch.object(harness, 'BASE', slots):
                for number, value in enumerate([alias_parent, alias_parent / 'Checklist', alias_parent / 'Checklist/missing']):
                    database = base / f'unicode-binding-{number}.sqlite';store_fixture(database, 2, [('project', {'id': 'project', 'root_path': str(value)})])
                    with self.assertRaisesRegex(ValueError, 'project reference into a Checklist data root'):
                        harness.require_local_paths(database, slots / 'slot-1/data')
                database = base / 'unicode-managed.sqlite'
                store_fixture(database, 2, [('attachment', attachment(alias_parent / 'Checklist/objects/missing'))])
                with self.assertRaisesRegex(ValueError, 'different Checklist data root'):
                    harness.require_local_paths(database, slots / 'slot-1/data', source_root=base / 'other-origin')
                result = harness.require_local_paths(database, slots / 'slot-1/data', source_root=live)
                self.assertEqual(result['managed_origin_absolute'], 1)
                database = base / 'unicode-wrong-family.sqlite'
                store_fixture(database, 2, [('attachment', attachment(alias_parent / 'Checklist/icons/missing'))])
                with self.assertRaisesRegex(ValueError, 'wrong family'):
                    harness.require_local_paths(database, slots / 'slot-1/data', source_root=live)

    def test_symlink_and_system_directory_aliases_preserve_managed_origin_boundary(self):
        with test_directory() as directory:
            base = Path(directory).resolve();origin = base / 'origin';origin.mkdir();slots = base / 'slots'
            foreign = slots / 'slot-2/data';(foreign / 'objects').mkdir(parents=True)
            (base / 'origin-alias').symlink_to(origin)
            (origin / 'objects').mkdir()
            database = base / 'origin-alias.sqlite';store_fixture(database, 2, [('attachment', attachment(base / 'origin-alias/objects/missing'))])
            with patch.object(harness, 'BASE', slots):
                self.assertEqual(harness.require_local_paths(database, slots / 'slot-1/data', source_root=origin)['managed_origin_absolute'], 1)
                (origin / 'objects').rmdir();(origin / 'objects').symlink_to(foreign / 'objects')
                with self.assertRaisesRegex(ValueError, 'different Checklist data root'):
                    harness.require_local_paths(database, slots / 'slot-1/data', source_root=origin)
            for number, (alias, physical) in enumerate([('/tmp', '/private/tmp'), ('/var', '/private/var')]):
                if not Path(alias).exists() or not Path(physical).exists() or not Path(alias).samefile(physical): continue
                for managed in [False, True]:
                    with self.subTest(alias=alias, managed=managed):
                        record = ('attachment', attachment(Path(alias) / 'objects/cl170-nonexistent')) if managed else ('project', {'id': 'project', 'root_path': alias})
                        database = base / f'system-alias-{number}-{managed}.sqlite';store_fixture(database, 2, [record])
                        with patch.object(harness, 'LIVE', Path(physical)), self.assertRaises(ValueError):
                            harness.require_local_paths(database, slots / 'slot-1/data', source_root=base / 'unrelated')

    def test_missing_case_and_nfd_binding_paths_use_cl169_overlap(self):
        with test_directory() as directory:
            base = Path(directory).resolve();slots = base / 'slots'
            for number, (live, alias) in enumerate([(base / 'Checklist', base / 'checklist'),
                    (base / 'Missing-Caf\u00e9', base / unicodedata.normalize('NFD', 'Missing-Caf\u00e9')),
                    (base / 'Stra\u00dfe/Child', base / 'STRASSE/child')]):
                database = base / f'folded-binding-{number}.sqlite';store_fixture(database, 2, [('project', {'id': 'project', 'root_path': str(alias)})])
                with patch.object(harness, 'LIVE', live), patch.object(harness, 'DEFAULT_LIVE', live), patch.object(harness, 'BASE', slots), \
                     patch.object(harness, 'checklist_root_overlap', wraps=harness.checklist_root_overlap) as overlap:
                    with self.assertRaisesRegex(ValueError, 'project reference into a Checklist data root'):
                        harness.require_local_paths(database, slots / 'slot-1/data')
                    overlap.assert_any_call(alias)

    def test_binding_refusals_call_the_shared_overlap_helpers(self):
        with test_directory() as directory:
            base = Path(directory).resolve();live = base / 'Checklist';live.mkdir();slots = base / 'slots'
            values = [('project', {'id': 'project', 'root_path': str(base)}),
                      ('attachment', dict(attachment(live / 'objects/missing'), mode='external_reference')),
                      ('request', {'id': 'request', 'responses': [{'files': [{'paths': [str(live / 'objects/missing')]}]}]})]
            with patch.object(harness, 'LIVE', live), patch.object(harness, 'BASE', slots):
                for number, record in enumerate(values):
                    database = base / f'shared-binding-{number}.sqlite';store_fixture(database, 2, [record])
                    with patch.object(harness, 'checklist_root_overlap', wraps=harness.checklist_root_overlap) as overlap, \
                         patch.object(harness, 'paths_overlap', wraps=harness.paths_overlap) as paths_overlap:
                        with self.assertRaisesRegex(ValueError, 'project reference into a Checklist data root'):
                            harness.require_local_paths(database, slots / 'slot-1/data')
                        overlap.assert_any_call(base if number == 0 else live / 'objects/missing')
                        self.assertTrue(paths_overlap.called)

    def test_normal_outside_roots_and_regular_file_bindings_remain_allowed(self):
        with test_directory() as directory:
            base = Path(directory).resolve();live = base / 'Checklist';live.mkdir();slots = base / 'slots'
            project = base / 'project';project.mkdir();leaf = base / 'README.md';leaf.write_text('outside')
            records = [('project', {'id': 'project', 'root_path': str(project)}),
                       ('attachment', dict(attachment(leaf), mode='external_reference')),
                       ('request', {'id': 'request', 'responses': [{'files': [{'paths': [str(leaf)], 'path_sha256': {str(leaf): 'hash'}}]}]})]
            with patch.object(harness, 'LIVE', live), patch.object(harness, 'DEFAULT_LIVE', live), patch.object(harness, 'BASE', slots):
                self.assertEqual(self.inspect(base, records)['external_project_path_occurrences'], 4)
                database = base / 'normalization-sibling.sqlite'
                store_fixture(database, 2, [('project', {'id': 'project', 'root_path': str(base / 'Checklist-elsewhere')} )])
                self.assertEqual(harness.require_local_paths(database, slots / 'slot-1/data')['external_project_path_occurrences'], 1)

    def test_path_comparison_failure_refuses_the_seed(self):
        with test_directory() as directory:
            base = Path(directory).resolve()
            with patch.object(harness, 'LIVE', base / 'Checklist'), patch.object(harness, 'checklist_root_overlap', side_effect=OSError('unavailable')):
                with self.assertRaisesRegex(ValueError, 'filesystem ancestry cannot be safely compared'):
                    self.inspect(base, [('project', {'id': 'project', 'root_path': str(base / 'outside')})])

    def test_inert_command_and_event_paths_are_not_file_authority(self):
        with test_directory() as directory:
            base = Path(directory).resolve();database = base / 'fixture.sqlite';store_fixture(database, 2)
            payload = {'path': str(harness.LIVE / 'objects/file'), 'workspace': '/project',
                       'files': [{'path': 'src/file'}], 'root_path': '../../old'}
            with closing(sqlite3.connect(database)) as db, db:
                db.create_collation('checklist_storage_v2', lambda a, b: (a.encode() > b.encode()) - (a.encode() < b.encode()))
                db.execute('INSERT INTO commands VALUES (?,?,?,?)', ('fixture', 'command', 'digest', json.dumps(payload)))
                db.execute('INSERT INTO events(id,actor,kind,occurred_at,data) VALUES (?,?,?,?,?)', ('event', 'fixture', 'fixture', 'now', json.dumps(payload)))
            before = harness.sha(database)
            result = harness.require_local_paths(database, base / 'data')
            self.assertEqual(result['inert_history_path_occurrences'], 8)
            self.assertEqual(harness.sha(database), before)

    def test_local_stored_path_cannot_follow_a_symlink_in_pending_or_published_data(self):
        for relative in [False, True, 'origin', 'destination-alias']:
            with test_directory() as directory:
                base = Path(directory).resolve();destination = base / 'data';outside = base / 'outside';outside.mkdir()
                alias = base / 'destination-alias';alias.symlink_to(destination)
                for name in ['.seed-data', 'data']:
                    copy = base / name;copy.mkdir();(copy / 'objects').symlink_to(outside)
                    database = copy / 'checklist.sqlite'
                    store_fixture(database, 2, [('attachment', attachment('/origin/objects/file' if relative == 'origin' else alias / 'objects/file' if relative == 'destination-alias' else 'objects/file' if relative else destination / 'objects/file'))])
                    with self.assertRaisesRegex(ValueError, 'symlink'):
                        harness.require_local_paths(database, destination, source_root='/origin')

    def test_source_additional_paths_are_project_relative_and_refuse_checklist_aliases(self):
        with test_directory() as directory:
            base = Path(directory).resolve();project = base / 'project';project.mkdir();live = base / 'live';live.mkdir()
            (project / 'alias').symlink_to(live)
            for number, value in enumerate(['../live/file', '/outside/file', 'alias/file']):
                database = base / f'additional-{number}.sqlite'
                store_fixture(database, 2, [('source_capture', {'id': 'capture', 'source_root': str(project), 'additional_paths': [value]})])
                with patch.object(harness, 'LIVE', live), self.assertRaises(ValueError):
                    harness.require_local_paths(database, base / 'data')
            database = base / 'nested.sqlite'
            store_fixture(database, 2, [('manifest', {'id': 'manifest', 'evidence': {'source_capture': {'source_root': str(project), 'additional_paths': ['src/file']}}})])
            self.assertEqual(harness.require_local_paths(database, base / 'data')['external_project_path_occurrences'], 2)

    def test_manifest_unknown_evidence_paths_seed_without_rewriting(self):
        # CL-402: even path-shaped descriptors in new fields are data.
        evidence = {key: value for key, value in [
            ('new_report', {'path': '/outside/report', 'mode': 'managed',
                            'source_capture': {'snapshot_path': '../../outside'}}),
            ('files', [{'path': '/outside/A.cs'}, {'path': '../relative'}, {'path': 'file:///outside/A.cs'}]),
            ('checks', [{'path': 'TestResults/run.xml', 'additional_paths': ['../outside']}]),
            ('additional_paths', ['/outside/file', 'file:///outside/file']),
            ('source_root', str(harness.LIVE)),
            ('source_files', [{'path': '/private/tmp/old-source.swift'}]),
            ('serialized', json.dumps({'artifact_refs': [{'mode': 'managed', 'path': '../../outside'}]})),
        ]}
        with test_directory() as directory:
            source, destination, manifest = self.fixture(Path(directory).resolve(), 3,
                [('manifest', {'id': 'manifest', 'evidence': evidence})])
            before = harness.sha(source / 'database.sqlite')
            seed = harness.snapshot_seed(source, destination)
            self.assertGreater(seed['path_inspection']['inert_history_path_occurrences'], 0)
            self.assertEqual(harness.sha(destination / 'checklist.sqlite'), before)
            self.assertEqual(before, manifest['databaseSHA256'])

    def test_manifest_file_evidence_fields_keep_unsafe_path_refusals(self):
        self.assertEqual(harness.MANIFEST_FILE_EVIDENCE_FIELDS,
                         {'source_capture', 'artifact_refs', 'playtest_bundle', 'acceptance_evidence'})
        for field in sorted(harness.MANIFEST_FILE_EVIDENCE_FIELDS):
            for value in ['../../outside/file', '/outside/file', 'file:///outside/file']:
                with self.subTest(field=field, value=value), test_directory() as directory:
                    if field == 'source_capture':
                        child = {'snapshot_path': value, 'files': []}
                    else:
                        # These consumers select attachment IDs, not inline paths.
                        # Malformed inline managed descriptors still fail closed.
                        child = {'mode': 'managed', 'path': value}
                        if field == 'playtest_bundle': child = {'log': child}
                        elif field == 'acceptance_evidence': child = [{'evidence_refs': [child]}]
                        else: child = [child]
                    with self.assertRaises(ValueError):
                        self.inspect(Path(directory).resolve(), [('manifest', {'id': 'manifest', 'evidence': {field: child}})])

    def test_manifest_file_evidence_keeps_managed_and_project_path_checks(self):
        for field in ['artifact_refs', 'playtest_bundle', 'acceptance_evidence']:
            with self.subTest(field=field), test_directory() as directory:
                counts = self.inspect(Path(directory).resolve(), [('manifest', {'id': 'manifest', 'evidence': {
                    field: {'mode': 'managed', 'path': 'objects/file'}}})])
                self.assertEqual(counts['managed_relative'], 1)
        for kind in ['fixture', 'review']:
            with self.subTest(kind=kind), test_directory() as directory, self.assertRaises(ValueError):
                self.inspect(Path(directory).resolve(), [(kind, {'id': 'record', 'evidence': {'files': [{'path': '/outside/file'}]}})])
        with test_directory() as directory:
            base = Path(directory).resolve(); project = base / 'project'; project.mkdir()
            live = base / 'live'; live.mkdir(); (project / 'alias').symlink_to(live)
            with patch.object(harness, 'LIVE', live), self.assertRaisesRegex(ValueError, 'Checklist data root'):
                self.inspect(base, [('manifest', {'id': 'manifest', 'evidence': {'source_capture': {
                    'source_root': str(project), 'additional_paths': ['alias/file']}}})])

    def test_captured_links_cannot_escape_the_captured_tree(self):
        for value in ['../../outside', '/outside', 'file\0bad']:
            with self.subTest(value=value), test_directory() as directory:
                with self.assertRaises(ValueError):
                    self.inspect(Path(directory).resolve(), [('source_capture', {'id': 'capture', 'files': [{'kind': 'symlink', 'path': 'dir/link', 'target': value}]})])

    def test_unknown_external_references_are_still_refused(self):
        for kind, record in [('project', {'id': 'project', 'icon': {'path': '/outside/icons/icon.png'}}),
                             ('source_capture', {'id': 'capture', 'root': '/outside/source-captures/one/source'})]:
            with self.subTest(kind=kind), test_directory() as directory:
                with self.assertRaisesRegex(ValueError, 'stored absolute path outside'):
                    self.inspect(Path(directory).resolve(), [(kind, record)])

    def test_slot_copy_inspection_includes_committed_wal_for_allowed_and_refused_paths(self):
        for bad in [False, True]:
            with self.subTest(bad=bad), test_directory() as directory, patch.object(harness, 'BASE', Path(directory).resolve()):
                source = harness.checked(2);source['data'].mkdir(parents=True)
                database = source['data'] / 'checklist.sqlite';store_fixture(database, 2)
                harness.save(source, {'slot': 2, 'build_id': 'fixture'})
                connection = sqlite3.connect(database)
                connection.create_collation('checklist_storage_v2', lambda a, b: (a.encode() > b.encode()) - (a.encode() < b.encode()))
                try:
                    connection.execute('PRAGMA journal_mode=WAL');connection.execute('PRAGMA wal_autocheckpoint=0')
                    value = harness.BASE / ('slot-3' if bad else 'slot-2') / 'data/objects/file'
                    connection.execute('INSERT INTO records VALUES (?,?,?,?,?)', ('attachment', 'project', 'attachment', 1, json.dumps(attachment(value))));connection.commit()
                    destination = harness.BASE / 'copy';destination.mkdir()
                    with patch.object(harness, 'stopped'):
                        if bad:
                            with self.assertRaisesRegex(ValueError, 'different Checklist data root'): harness.slot_seed(source, destination)
                        else:
                            result = harness.slot_seed(source, destination)
                            self.assertEqual(result['path_inspection']['managed_origin_absolute'], 1)
                finally: connection.close()

    def test_refused_create_publishes_neither_data_nor_app_and_cannot_start(self):
        with test_directory() as directory, patch.object(harness, 'BASE', Path(directory).resolve()):
            base = harness.BASE;source, _, _ = self.fixture(base, 2, [('attachment', attachment('../../external/objects/file'))])
            p = harness.checked(1)
            manifest = {'build_id': 'fixture', 'source_fingerprint': 'b' * 64}
            args = SimpleNamespace(slot=1, replace=False, seed='backup:' + str(source), session_id='slot-fixture')
            with patch.dict(os.environ, {'CODEX_THREAD_ID': '', 'CLAUDE_SESSION_ID': '', 'CLAUDE_CODE_SESSION_ID': '', 'CHECKLIST_SESSION_ID': ''}), patch.object(harness, 'stopped'), patch.object(harness, 'stage_selection', return_value=(base, manifest)), patch.object(harness, 'sign_identity', return_value='-'), patch.object(harness, 'require_managed_path_support', return_value=4), patch.object(harness, 'run') as run:
                with self.assertRaisesRegex(ValueError, 'managed.path contract'): harness.create(args, p)
                marker = json.loads((p['folder'] / '.checklist-workspace.json').read_text())
                self.assertFalse(marker['released'])
                self.assertEqual(marker['source_fingerprint'], 'b' * 64)
                self.assertFalse(p['data'].exists());self.assertFalse(p['bundle'].exists())
                self.assertEqual(harness.load(p)['mode'], 'refused')
                with self.assertRaisesRegex(ValueError, 'managed.path contract'): harness.start(SimpleNamespace(gui=False, slot=1), p)
                run.assert_not_called()

    def test_create_with_tmpdir_in_another_marked_scratch_session(self):
        with test_directory() as directory, patch.dict(os.environ,
                {'CODEX_THREAD_ID': '', 'CLAUDE_SESSION_ID': '', 'CLAUDE_CODE_SESSION_ID': '', 'CHECKLIST_SESSION_ID': ''}):
            scratch = Path(directory) / 'other-session/scratchpad'
            scratch.mkdir(parents=True)
            harness.mark_qualification(scratch, 'b' * 64, 'fake caller scratch',
                                       session_id='other-session')
            with patch.dict(os.environ, TMPDIR=str(scratch)), \
                 patch.object(tempfile, 'tempdir', str(scratch)):
                # Runs create and inspects its real marker, without borrowing
                # this unrelated scratch session for the slot fixture.
                self.test_refused_create_publishes_neither_data_nor_app_and_cannot_start()
            child = scratch / 'foreign-slot'; child.mkdir()
            with self.assertRaisesRegex(ValueError, 'another scratch session'):
                harness.mark_qualification(child, 'b' * 64, 'foreign fixture',
                                           session_id='slot-fixture')

    def test_refused_seed_still_exposes_the_promotion_gate(self):
        with test_directory() as directory, patch.object(harness, 'BASE', Path(directory).resolve()):
            selected = {'slot': 1, 'build_id': 'build', 'source_fingerprint': 'fingerprint', 'stage_path': '/synthetic/stage',
                        'seed': {'kind': 'empty'}, 'checks': {'build_id': 'build', 'source_fingerprint': 'fingerprint', 'passed': True}}
            other = harness.checked(2);other['folder'].mkdir()
            harness.save(other, dict(selected, slot=2, seed={'kind': 'refused', 'reason': harness.RELOCATION_REQUIRED}))
            original_load = harness.load
            def load(p): return selected if p['folder'] == harness.checked(1)['folder'] else original_load(p)
            output = io.StringIO()
            with patch.object(harness, 'load', side_effect=load), patch.object(harness, 'bundle_check') as bundle, redirect_stdout(output):
                with self.assertRaisesRegex(ValueError, 'all gates must pass'):
                    harness.promote(SimpleNamespace(dry_run=True), harness.checked(1))
                bundle.assert_called_once_with(harness.checked(1), selected)
            self.assertIn('selected_build_check: PASS', output.getvalue())
            self.assertIn('live_snapshot_check_same_build: FAIL', output.getvalue())

    def test_schema_three_copy_accepts_inert_receipts_and_local_capture_lookup(self):
        with test_directory() as directory:
            base = Path(directory).resolve()
            source, destination, manifest = self.fixture(base, 3)
            with closing(sqlite3.connect(source / 'database.sqlite')) as db, db:
                db.create_collation('checklist_storage_v2', lambda a, b: (a.encode() > b.encode()) - (a.encode() < b.encode()))
                for key, value in [
                    ('preupgrade_snapshot', {'path': str(harness.LIVE / 'backups/snapshot-old'), 'protected': True}),
                    ('backup-generation:old', {'state': 'complete', 'objects': [{'path': str(harness.LIVE / 'objects/file'), 'sha256': 'a' * 64, 'size': 7}]}),
                    ('managed-capture-paths-v3', [{'stored': str(harness.LIVE / 'source-captures/project/capture/source'), 'relative': 'source-captures/project/capture/source'}])]:
                    db.execute('INSERT INTO metadata VALUES (?,?)', (key, json.dumps(value)))
            manifest.update(databaseSHA256=harness.sha(source / 'database.sqlite'), databaseSize=(source / 'database.sqlite').stat().st_size)
            (source / 'manifest.json').write_text(json.dumps(manifest))
            seed = harness.snapshot_seed(source, destination)
            self.assertEqual(seed['path_inspection']['inert_metadata_path_occurrences'], 3)
            self.assertEqual(seed['path_inspection']['managed_relative'], 1)
            self.assertEqual(harness.sha(destination / 'checklist.sqlite'), manifest['databaseSHA256'])

    def storage_summary_fixture(self, base, key, value, records=()):
        data = base / 'slot-4/data';data.mkdir(parents=True)
        database = data / 'checklist.sqlite';store_fixture(database, 3, records)
        with closing(sqlite3.connect(database)) as db, db:
            db.create_collation('checklist_storage_v2', lambda a, b: (a.encode() > b.encode()) - (a.encode() < b.encode()))
            db.execute('INSERT INTO metadata VALUES (?,?)', (key, json.dumps(value)))
        return database, data

    def storage_copy_summary(self, key, path, source_root):
        # StorageRecovery/StorageRestore summaries passed to recordStorageCopyObservation.
        summary = {'kind': 'backup' if key.endswith('-backup') else 'restore_copy',
                   'operation_id': '40000000-0000-4000-8000-000000000004', 'path': str(path),
                   'source_root': str(source_root), 'store_id': '20000000-0000-4000-8000-000000000002',
                   'captured_at': '2026-10-24T00:00:00Z', 'verified_at': '2026-10-24T00:01:00Z',
                   'verification': 'manifest_database_managed_files', 'manifest_sha256': 'a' * 64,
                   'usage': {'logical_bytes': 100, 'allocated_file_bytes': 4096, 'file_count': 3,
                             'measured_at': '2026-10-24T00:01:00Z',
                             'scope': 'verified_copy_files_excluding_directories',
                             'exclusive_physical_bytes': None, 'physical_reclaimable_bytes': None,
                             'shared_extents': 'not_deduplicated', 'availability': 'not_rechecked'}}
        if key.endswith('-rehearsal'):
            summary.update(verification='copy_integrity_and_authority_fencing', native_startup_verified=False)
        return summary

    def live_summary_fixture(self, base, key, overrides=None, records=()):
        source, destination, manifest = self.fixture(base, 3, records)
        live = base / 'Checklist'
        (live / 'backups').mkdir(parents=True)
        published = live / 'backups/snapshot-fixture';source.rename(published)
        summary = self.storage_copy_summary(key, live / 'backups/snapshot-earlier', live)
        summary.update(overrides or {})
        with closing(sqlite3.connect(published / 'database.sqlite')) as db, db:
            db.create_collation('checklist_storage_v2', lambda a, b: (a.encode() > b.encode()) - (a.encode() < b.encode()))
            db.execute('INSERT INTO metadata VALUES (?,?)', (key, json.dumps(summary)))
        manifest.update(sourceRoot=str(live), databaseSHA256=harness.sha(published / 'database.sqlite'),
                        databaseSize=(published / 'database.sqlite').stat().st_size)
        (published / 'manifest.json').write_text(json.dumps(manifest))
        (published / 'intent.json').write_text(json.dumps({'format': '1', 'kind': manifest['kind'],
            'operation_id': manifest['operationID'], 'store_id': manifest['storeID'], 'source_root': manifest['sourceRoot']}))
        data = base / 'slots/slot-4/data'
        return published, destination, live, data, summary

    def test_live_backup_summary_seed_and_restart_keep_only_recorded_source_paths(self):
        for key in ['storage-last-verified-backup', 'storage-last-verified-rehearsal']:
            with self.subTest(key=key), test_directory() as directory:
                base = Path(directory).resolve()
                source, destination, live, data, summary = self.live_summary_fixture(base, key)
                with patch.object(harness, 'LIVE', live), patch.object(harness, 'DEFAULT_LIVE', live), patch.object(harness, 'BASE', data.parent.parent):
                    seed = harness.snapshot_seed(source, destination, destination_root=data)
                    self.assertTrue(seed['live_snapshot'])
                    self.assertEqual(seed['source_summary_paths'], {key: {field: summary[field] for field in ['path', 'source_root']}})
                    self.assertEqual(seed['path_inspection']['inert_metadata_path_occurrences'], 2)
                    self.assertEqual(harness.sha(destination / 'checklist.sqlite'), harness.sha(source / 'database.sqlite'))
                    p = harness.checked(4);p['folder'].mkdir(parents=True)
                    destination.rename(data)
                    metadata = {'slot': 4, 'stage_path': str(base / 'stage'), 'build_id': 'fixture',
                                'source_fingerprint': 'fixture', 'seed': seed, 'mode': 'stopped'}
                    harness.save(p, metadata)
                    healthy = {'data': {'name': 'Checklist', 'version': 'fixture', 'capabilities': ['durable_store']}}
                    with patch.object(harness, 'bundle_check', return_value={}), patch.object(harness, 'require_managed_path_support', return_value=4), \
                         patch.object(harness, 'launch_state', return_value={'registered': True}), \
                         patch.object(harness, 'service_status', return_value=healthy), \
                         patch.object(harness, 'processes', return_value={'app': [], 'service': [], 'cli': []}), \
                         patch.object(harness, 'run', return_value=subprocess.CompletedProcess([], 0, '', '')) as run, \
                         redirect_stdout(io.StringIO()):
                        harness.start(SimpleNamespace(slot=4, gui=False), p)
                        harness.check(p)
                        # A later summary may use its own slot, but cannot introduce
                        # another origin path, move a source value or invent a key.
                        for case in ['own_slot', 'new_source', 'moved_field', 'new_key', 'missing_provenance']:
                            changed = dict(summary, path=str(p['folder'] / 'backup'), source_root=str(data))
                            changed_key = key
                            if case == 'new_source': changed['path'] = str(live / 'backups/snapshot-new')
                            if case == 'moved_field': changed['path'] = summary['source_root']
                            if case == 'new_key': changed_key = 'storage-last-verified-other';changed = summary
                            if case == 'missing_provenance':
                                changed = summary
                                metadata['seed'] = dict(seed, source_summary_paths={});harness.save(p, metadata)
                            with closing(sqlite3.connect(data / 'checklist.sqlite')) as db, db:
                                db.create_collation('checklist_storage_v2', lambda a, b: (a.encode() > b.encode()) - (a.encode() < b.encode()))
                                db.execute('DELETE FROM metadata WHERE key=?', (key,))
                                db.execute('INSERT OR REPLACE INTO metadata VALUES (?,?)', (changed_key, json.dumps(changed)))
                            if case == 'own_slot': harness.start(SimpleNamespace(slot=4, gui=False), p)
                            else:
                                with self.assertRaisesRegex(ValueError, 'outside the destination slot root'):
                                    harness.start(SimpleNamespace(slot=4, gui=False), p)
                            if changed_key != key:
                                with closing(sqlite3.connect(data / 'checklist.sqlite')) as db, db:
                                    db.create_collation('checklist_storage_v2', lambda a, b: (a.encode() > b.encode()) - (a.encode() < b.encode()))
                                    db.execute('DELETE FROM metadata WHERE key=?', (changed_key,))
                        self.assertEqual(run.call_count, 2)  # Mocked CLI/MCP only.

    def test_live_backup_summary_refusals_keep_exact_errors_before_copy(self):
        for key, field, case in itertools.product(
                ['storage-last-verified-backup', 'storage-last-verified-rehearsal'], ['path', 'source_root'],
                ['outside', 'sibling', 'other_slot', 'source_object', 'relative', 'traversing', 'dot', 'empty_component', 'nul', 'url']):
            with self.subTest(key=key, field=field, case=case), test_directory() as directory:
                base = Path(directory).resolve();live = base / 'Checklist'
                value = {'outside': str(base / 'outside/backup'), 'sibling': str(base / 'Checklist-old/backups/file'),
                         'other_slot': str(base / 'slots/slot-3/data'), 'source_object': str(live / 'objects/file'),
                         'relative': 'backups/file', 'traversing': str(live) + '/backups/../file',
                         'dot': str(live) + '/backups/./file', 'empty_component': str(live) + '//backups/file',
                         'nul': str(live / 'backups/file') + '\0', 'url': (live / 'backups/file').as_uri()}[case]
                source, destination, live, data, _ = self.live_summary_fixture(base, key, {field: value})
                cause = ('a stored absolute path outside the destination slot root' if case in ['outside', 'sibling', 'other_slot', 'source_object'] else
                         'a stored file URL' if case == 'url' else 'a relative, malformed or traversing stored file path')
                with patch.object(harness, 'LIVE', live), self.assertRaises(ValueError) as raised:
                    harness.snapshot_seed(source, destination, destination_root=data)
                self.assertEqual(str(raised.exception), 'Seed contains ' + cause + ' (metadata.value.' + field + '). ' + harness.RELOCATION_REQUIRED)
                self.assertEqual(list(destination.iterdir()), [])

    def test_live_summary_exception_requires_published_origin_and_stays_top_level(self):
        for case in ['unpublished', 'different_origin', 'unknown_metadata', 'other_field', 'nested', 'record']:
            with self.subTest(case=case), test_directory() as directory:
                base = Path(directory).resolve();live = base / 'Checklist'
                key = 'unknown' if case == 'unknown_metadata' else 'storage-last-verified-backup'
                overrides = {'database_path': str(live / 'backups/file')} if case == 'other_field' else {}
                if case == 'nested': overrides = {'nested': {'path': str(live / 'backups/file')}}
                records = [('fixture', {'id': 'fixture', 'path': str(live / 'backups/file')})] if case == 'record' else ()
                source, destination, live, data, _ = self.live_summary_fixture(base, key, overrides, records)
                if case == 'unpublished':
                    moved = base / 'snapshot-moved';source.rename(moved);source = moved
                if case == 'different_origin':
                    for name, field in [('manifest.json', 'sourceRoot'), ('intent.json', 'source_root')]:
                        file = source / name;value = json.loads(file.read_text());value[field] = str(base / 'other-origin');file.write_text(json.dumps(value))
                with patch.object(harness, 'LIVE', live), self.assertRaisesRegex(ValueError, 'outside the destination slot root'):
                    harness.snapshot_seed(source, destination, destination_root=data)
                self.assertEqual(list(destination.iterdir()), [])

    def test_live_summary_source_paths_are_display_only_without_filesystem_access(self):
        for immutable in [True, False]:
            with self.subTest(immutable=immutable), test_directory() as directory:
                base = Path(directory).resolve();live = base / 'Checklist'
                key = 'storage-last-verified-backup'
                summary = self.storage_copy_summary(key, live / 'backups/file', live)
                database, data = self.storage_summary_fixture(base, key, summary)
                live.symlink_to(base / 'outside')
                recorded = {key: {field: summary[field] for field in ['path', 'source_root']}}
                with ExitStack() as stack:
                    for name in ['stat', 'lstat', 'resolve', 'open']:
                        stack.enter_context(patch.object(Path, name, side_effect=AssertionError('source summary accessed')))
                    stack.enter_context(patch.object(harness, 'contained', side_effect=AssertionError('source summary inspected')))
                    result = harness.require_local_paths(database, data, immutable=immutable, summary_source_root=live)
                    self.assertEqual(result['source_summary_paths'], recorded)
                    harness.require_local_paths(database, data, immutable=immutable, summary_source_root=live, summary_source_paths=recorded)

    def test_storage_summary_inside_slot_is_inert_without_filesystem_access(self):
        for key, immutable, source in itertools.product(
                ['storage-last-verified-backup', 'storage-last-verified-rehearsal'], [True, False], ['data', 'source']):
            with self.subTest(key=key, immutable=immutable, source=source), test_directory() as directory:
                base = Path(directory).resolve()
                summary = base / 'slot-4/backup'
                source_root = base / 'slot-4' / source
                database, data = self.storage_summary_fixture(base, key, self.storage_copy_summary(key, summary, source_root))
                # Even a symlink is only summary text: never follow or open it.
                summary.symlink_to(base / 'outside')
                if source == 'source': source_root.symlink_to(base / 'outside-source')
                before = harness.sha(database)
                with ExitStack() as stack:
                    for name in ['stat', 'lstat', 'resolve', 'open']:
                        stack.enter_context(patch.object(Path, name, side_effect=AssertionError('summary path was accessed')))
                    stack.enter_context(patch.object(harness, 'contained', side_effect=AssertionError('summary path was inspected')))
                    result = harness.require_local_paths(database, data, immutable=immutable)
                self.assertEqual(result['inert_metadata_path_occurrences'], 2)
                self.assertEqual(harness.sha(database), before)

    def test_storage_summary_outside_relative_and_traversing_paths_keep_errors(self):
        for key, immutable, field, case in itertools.product(
                ['storage-last-verified-backup', 'storage-last-verified-rehearsal'], [True, False], ['path', 'source_root'],
                ['outside', 'sibling', 'live', 'other_slot', 'relative', 'traversing', 'dot', 'empty_component', 'nul', 'url']):
            with self.subTest(key=key, immutable=immutable, field=field, case=case), test_directory() as directory:
                base = Path(directory).resolve()
                value = {'outside': str(base / 'outside/backup'), 'sibling': str(base / 'slot-40/backup'),
                         'live': str(harness.LIVE), 'other_slot': str(base / 'slot-3/data'),
                         'relative': 'slot-4/backup', 'traversing': str(base / 'slot-4') + '/data/../backup',
                         'dot': str(base / 'slot-4') + '/./backup', 'empty_component': str(base / 'slot-4') + '//backup',
                         'nul': str(base / 'slot-4/backup') + '\0', 'url': (base / 'slot-4/backup').as_uri()}[case]
                summary = self.storage_copy_summary(key, base / 'slot-4/backup', base / 'slot-4/data')
                summary[field] = value
                database, data = self.storage_summary_fixture(base, key, summary)
                cause = ('a stored absolute path outside the destination slot root' if case in ['outside', 'sibling', 'live', 'other_slot'] else
                         'a stored file URL' if case == 'url' else 'a relative, malformed or traversing stored file path')
                with self.assertRaises(ValueError) as raised:
                    harness.require_local_paths(database, data, immutable=immutable)
                self.assertEqual(str(raised.exception), 'Seed contains ' + cause + ' (metadata.value.' + field + '). ' + harness.RELOCATION_REQUIRED)

    def test_storage_summary_exception_does_not_relax_other_strict_fields(self):
        for case in ['unknown_metadata', 'other_field', 'nested_path', 'record_path']:
            with self.subTest(case=case), test_directory() as directory:
                base = Path(directory).resolve();value = str(base / 'slot-4/backup')
                key = 'unknown' if case == 'unknown_metadata' else 'storage-last-verified-backup'
                summary = {'path': value}
                records = ()
                if case == 'other_field': summary = {'database_path': value}
                if case == 'nested_path': summary = {'nested': {'path': value}}
                if case == 'record_path':
                    summary = {'path': value};records = [('fixture', {'id': 'fixture', 'path': value})]
                database, data = self.storage_summary_fixture(base, key, summary, records)
                with self.assertRaisesRegex(ValueError, 'a stored absolute path outside the destination slot root'):
                    harness.require_local_paths(database, data)

    def test_storage_summary_source_root_exception_stays_top_level_and_metadata_only(self):
        for case in ['unknown_metadata', 'nested', 'record']:
            with self.subTest(case=case), test_directory() as directory:
                base = Path(directory).resolve()
                key = 'unknown' if case == 'unknown_metadata' else 'storage-last-verified-backup'
                summary = {'source_root': str(harness.LIVE)}
                records = ()
                if case == 'nested': summary = {'nested': summary}
                if case == 'record':
                    records = [('fixture', {'id': 'fixture', **summary})]
                    summary = self.storage_copy_summary(key, base / 'slot-4/backup', base / 'slot-4/data')
                database, data = self.storage_summary_fixture(base, key, summary, records)
                with self.assertRaisesRegex(ValueError, 'a project reference into a Checklist data root'):
                    harness.require_local_paths(database, data)

    def test_start_and_check_accept_inside_slot_storage_summary(self):
        for key in ['storage-last-verified-backup', 'storage-last-verified-rehearsal']:
            with self.subTest(key=key), test_directory() as directory:
                base = Path(directory).resolve()
                self.storage_summary_fixture(base, key, self.storage_copy_summary(key, base / 'slot-4/backup', base / 'slot-4/data'))
                with patch.object(harness, 'BASE', base):
                    p = harness.checked(4)
                metadata = {'slot': 4, 'stage_path': str(base / 'stage'), 'build_id': 'fixture',
                            'source_fingerprint': 'fixture', 'seed': {'kind': 'backup'}, 'mode': 'stopped'}
                harness.save(p, metadata)
                healthy = {'data': {'name': 'Checklist', 'version': 'fixture', 'capabilities': ['durable_store']}}
                with patch.object(harness, 'BASE', base), patch.object(harness, 'bundle_check', return_value={}), patch.object(harness, 'require_managed_path_support', return_value=4), \
                     patch.object(harness, 'launch_state', return_value={'registered': True}), \
                     patch.object(harness, 'service_status', return_value=healthy), \
                     patch.object(harness, 'processes', return_value={'app': [], 'service': [], 'cli': []}), \
                     patch.object(harness, 'run', return_value=subprocess.CompletedProcess([], 0, '', '')) as run, \
                     redirect_stdout(io.StringIO()):
                    harness.start(SimpleNamespace(slot=4, gui=False), p)
                    harness.check(p)
                self.assertEqual(harness.load(p)['mode'], 'headless')
                self.assertTrue(harness.load(p)['checks']['passed'])
                self.assertEqual(run.call_count, 2)  # Only mocked CLI/MCP smokes, no native process.

    def test_capture_lookup_local_targets_and_unknown_metadata_keep_refusals(self):
        for number, (key, value) in enumerate([
            ('managed-capture-paths-v3', [{'stored': '/old/source-captures/project/capture/source', 'relative': str(harness.LIVE / 'source-captures/project/capture/source')}]),
            ('managed-capture-paths-v3', [{'stored': '/old/source-captures/project/capture/source', 'relative': 'source-captures/../outside'}]),
            ('managed-capture-paths-v3', [{'stored': '/old/source-captures/project/capture/source', 'relative': 'icons/wrong-family'}]),
            ('managed-capture-paths-v3', [{'stored': 'file:///old/source-captures/project/capture/source', 'relative': 'source-captures/project/capture/source'}]),
            ('unknown', {'path': str(harness.LIVE / 'objects/file')}),
            ('preupgrade_snapshot', {'path': 'file:///old/backups/snapshot'}),
            ('backup-generation:old', {'objects': [{'path': 'FILE:///old/objects/file'}]})]):
            with self.subTest(key=key, value=value), test_directory() as directory:
                base = Path(directory).resolve();database = base / 'fixture.sqlite';store_fixture(database, 3)
                with closing(sqlite3.connect(database)) as db, db:
                    db.create_collation('checklist_storage_v2', lambda a, b: (a.encode() > b.encode()) - (a.encode() < b.encode()))
                    db.execute('INSERT INTO metadata VALUES (?,?)', (key, json.dumps(value)))
                with self.assertRaises(ValueError): harness.require_local_paths(database, base / 'data', source_root='/owned/source')

    def test_old_staged_binary_cannot_start_a_relaxed_seed(self):
        with test_directory() as directory, patch.object(harness, 'BASE', Path(directory).resolve() / 'slots'):
            base = Path(directory).resolve();p = harness.paths(1)
            metadata = {'seed': {'kind': 'backup', 'source_root': str(harness.LIVE)}, 'mode': 'stopped', 'stage_path': str(base)}
            with patch.object(harness, 'load', return_value=metadata), patch.object(harness, 'bundle_check', return_value={'inputs': []}), patch.object(harness, 'run') as run:
                with self.assertRaisesRegex(ValueError, 'predates.*managed.path contract'):
                    harness.start(SimpleNamespace(gui=False, slot=1), p)
                run.assert_not_called()

    def test_seed_requires_hash_bound_schema_three_migration_in_stage(self):
        with test_directory() as directory:
            base = Path(directory).resolve();migration = base / 'source/Sources/ChecklistCore/SchemaMigrations.swift'
            migration.parent.mkdir(parents=True);migration.write_text('static var managedPathsLedger = "schema3"; "PRAGMA user_version=3"')
            manifest = {'inputs': [{'path': 'Sources/ChecklistCore/ManagedPaths.swift', 'sha256': 'resolver'},
                                   {'path': 'Sources/ChecklistCore/SchemaMigrations.swift', 'sha256': harness.sha(migration)}]}
            self.assertEqual(harness.require_managed_path_support(base, manifest), 3)
            migration.write_text('schema2')
            with self.assertRaisesRegex(ValueError, 'verified schema-3'): harness.require_managed_path_support(base, manifest)
            manifest['inputs'][1]['sha256'] = harness.sha(migration)
            with self.assertRaisesRegex(ValueError, 'verified schema-3'): harness.require_managed_path_support(base, manifest)


class BackupMetadataSeedIsolationTests(unittest.TestCase):
    def database(self, base, key, value):
        database = base / 'fixture.sqlite'
        store_fixture(database, 5)
        with closing(sqlite3.connect(database)) as db, db:
            db.create_collation('checklist_storage_v2', lambda a, b: (a.encode() > b.encode()) - (a.encode() < b.encode()))
            db.execute('INSERT INTO metadata VALUES (?,?)', (key, json.dumps(value)))
        return database

    def test_automatic_retention_receipt_is_inert_but_pending_authority_is_not(self):
        with test_directory() as directory:
            base = Path(directory).resolve(); origin = base / 'original'; origin.mkdir()
            value = {'moved_to_trash': [{'path': str(origin / 'backups/snapshot-old'),
                                        'trash_path': str(origin / '.Trash/snapshot-old')}],
                     'owner_confirmation': {'source_root': str(origin)}}
            database = self.database(base, 'backup-automatic-prune-last', value)
            with patch.object(harness, 'LIVE', origin), patch.object(harness, 'checklist_root_overlap') as ancestry:
                result = harness.require_local_paths(database, base / 'data')
            self.assertEqual(result['inert_metadata_path_occurrences'], 3)
            ancestry.assert_not_called()
        with test_directory() as directory:
            base = Path(directory).resolve(); origin = base / 'original'; origin.mkdir()
            database = self.database(base, 'backup-automatic-prune-pending',
                {'source_root': str(origin), 'params': {'command_id': 'command', 'preview_sha256': 'a' * 64}})
            with patch.object(harness, 'LIVE', origin), self.assertRaisesRegex(ValueError, 'Checklist data root'):
                harness.require_local_paths(database, base / 'data')

    def test_bound_retention_consent_root_is_provenance_only_at_its_exact_field(self):
        for value, allowed in [
            ({'automatic_prune': True, 'owner_confirmation': {'source_root': '/historical/ChecklistRoot', 'incarnation': 'copy-fenced'}}, True),
            ({'owner_confirmation': {'source_root': 'file:///historical/ChecklistRoot'}}, False),
            ({'owner_confirmation': {'source_root': '/historical/../ChecklistRoot'}}, False),
            ({'nested': {'owner_confirmation': {'source_root': '/historical/ChecklistRoot'}}}, False),
        ]:
            with self.subTest(value=value), test_directory() as directory:
                base = Path(directory).resolve(); database = self.database(base, 'backup-retention-settings', value)
                if allowed:
                    with patch.object(harness, 'checklist_root_overlap') as ancestry:
                        result = harness.require_local_paths(database, base / 'data')
                    self.assertEqual(result['inert_metadata_path_occurrences'], 1); ancestry.assert_not_called()
                else:
                    with patch.object(harness, 'checklist_root_overlap', return_value='live'), self.assertRaises(ValueError):
                        harness.require_local_paths(database, base / 'data')

    def test_retention_history_is_inert_and_other_metadata_paths_stay_refused(self):
        moved = {'moved_to_trash': [{'path': '/historical/Trash/snapshot-a', 'generation_key': 'backup-generation:a'}], 'retained_snapshots': [{'path': '/historical/backups/snapshot-b'}]}
        with test_directory() as directory:
            base = Path(directory).resolve()
            database = self.database(base, 'backup-pruned:' + 'a' * 36, moved)
            with patch.object(harness, 'checklist_root_overlap') as ancestry:
                result = harness.require_local_paths(database, base / 'data')
            self.assertEqual(result['inert_metadata_path_occurrences'], 2); ancestry.assert_not_called()
        with test_directory() as directory:
            base = Path(directory).resolve()
            database = self.database(base, 'backup-other:' + 'a' * 36, moved)
            with patch.object(harness, 'checklist_root_overlap', return_value='live'), self.assertRaises(ValueError):
                harness.require_local_paths(database, base / 'data')

    def test_fenced_automatic_retention_intent_is_inert_audit_without_file_authority(self):
        with test_directory() as directory:
            base = Path(directory).resolve()
            value = {'reason': 'installation_binding_changed',
                     'original_intent': json.dumps({'source_root': '/historical/ChecklistRoot', 'params': {'command_id': 'old'}}),
                     'owner_confirmation': {'source_root': '/historical/ChecklistRoot'}}
            database = self.database(base, 'backup-automatic-prune-fenced:' + 'a' * 64, value)
            with patch.object(harness, 'checklist_root_overlap') as ancestry:
                result = harness.require_local_paths(database, base / 'data')
            self.assertEqual(result['inert_metadata_path_occurrences'], 2); ancestry.assert_not_called()

    def test_schema_five_snapshot_seed_keeps_catalog_and_protected_history_without_rewriting(self):
        with test_directory() as directory:
            base = Path(directory).resolve()
            source, destination, manifest = SnapshotLogicTests.fixture(self, base, 5)
            relative = 'objects/backup-catalogs/' + 'a' * 64 + '.json'
            catalog_file = source / 'managed' / relative
            catalog_file.parent.mkdir(); catalog_file.write_bytes(b'historical receipt')
            catalog = {'path': relative, 'sha256': harness.sha(catalog_file), 'size': catalog_file.stat().st_size,
                       'object_count': 1, 'key_root': '/historical/ChecklistRoot'}
            with closing(sqlite3.connect(source / 'database.sqlite')) as db, db:
                db.create_collation('checklist_storage_v2', lambda a, b: (a.encode() > b.encode()) - (a.encode() < b.encode()))
                db.execute('INSERT INTO metadata VALUES (?,?)', ('backup-historical-catalog:old', json.dumps(catalog)))
                db.execute('INSERT INTO metadata VALUES (?,?)', ('backup-protected-history', json.dumps([
                    {'path': '/historical/ChecklistRoot/backups/snapshot-old', 'protected': True}])))
            manifest['objects'].append({'sha256': harness.sha(catalog_file), 'size': catalog_file.stat().st_size,
                                        'descriptor': {'kind': 'file', 'relativePath': relative, 'executable': False}})
            manifest.update(databaseSHA256=harness.sha(source / 'database.sqlite'), databaseSize=(source / 'database.sqlite').stat().st_size)
            (source / 'manifest.json').write_text(json.dumps(manifest))
            with patch.object(harness, 'checklist_root_overlap', wraps=harness.checklist_root_overlap) as ancestry:
                seed = harness.snapshot_seed(source, destination, current_schema=5)
            self.assertEqual(seed['path_inspection']['managed_relative'], 1)
            self.assertEqual(seed['path_inspection']['inert_metadata_path_occurrences'], 2)
            self.assertEqual((destination / relative).read_bytes(), b'historical receipt')
            self.assertEqual(harness.sha(destination / 'checklist.sqlite'), manifest['databaseSHA256'])
            self.assertFalse(any(str(call.args[0]).startswith('/historical/') for call in ancestry.call_args_list))

    def test_catalog_descriptor_remains_relative_in_its_family_and_local_symlinks_are_refused(self):
        for path in ['objects/../outside', 'icons/catalog.json', '/historical/objects/backup-catalogs/catalog.json',
                     'objects/backup-catalogs/catalog.json']:
            with self.subTest(path=path), test_directory() as directory:
                base = Path(directory).resolve()
                if path == 'objects/backup-catalogs/catalog.json':
                    (base / 'objects').mkdir()
                    (base / 'objects/backup-catalogs').symlink_to('/historical/outside')
                database = self.database(base, 'backup-historical-catalog:old',
                    {'path': path, 'key_root': '/historical/ChecklistRoot'})
                with self.assertRaises(ValueError): harness.require_local_paths(database, base / 'data')

    def test_catalog_provenance_exception_stays_top_level_and_unknown_metadata_stays_strict(self):
        for key, value in [
            ('unknown', {'key_root': '/historical/ChecklistRoot'}),
            ('backup-historical-catalog:old', {'nested': {'key_root': '/historical/ChecklistRoot'}}),
            ('backup-historical-catalog:old', {'database_path': '/historical/database.sqlite'}),
            ('backup-historical-catalog:old', {'key_root': 'file:///historical/ChecklistRoot'}),
            ('backup-historical-catalog:old', {'key_root': '/historical/../ChecklistRoot'}),
            ('backup-protected-history', [{'path': 'file:///historical/snapshot'}]),
        ]:
            with self.subTest(key=key, value=value), test_directory() as directory:
                base = Path(directory).resolve(); database = self.database(base, key, value)
                with self.assertRaises(ValueError): harness.require_local_paths(database, base / 'data')


class LiveRootTests(unittest.TestCase):
    def setUp(self):
        # Root-admission cases supply their own creator; never inherit the host caller.
        identity = patch.dict(os.environ, {'CODEX_THREAD_ID': '', 'CLAUDE_SESSION_ID': '', 'CLAUDE_CODE_SESSION_ID': '', 'CHECKLIST_SESSION_ID': ''})
        identity.start();self.addCleanup(identity.stop)

    def test_checked_refuses_another_slots_aliased_root(self):
        with test_directory() as directory:
            fixture = Path(directory).resolve()
            with patch.object(harness, 'BASE', fixture / 'instances'), patch.object(harness, 'LIVE', fixture / 'live'):
                first, second = harness.paths(1), harness.paths(2)
                first['data'].mkdir(parents=True); second['folder'].mkdir()
                second['data'].symlink_to(first['data'])
                with self.assertRaisesRegex(ValueError, 'Checklist root slot-2'): harness.checked(1)
                with self.assertRaisesRegex(ValueError, 'Checklist root slot-1'): harness.checked(2)

    def test_checklist_root_overlap_labels_and_exclusions(self):
        with test_directory() as directory:
            fixture = Path(directory).resolve()
            with patch.object(harness, 'BASE', fixture / 'Café/Test Instances'), patch.object(harness, 'LIVE', fixture / 'Live'):
                harness.LIVE.mkdir()
                for number in range(1, 5): harness.paths(number)['data'].mkdir(parents=True)
                self.assertEqual(harness.checklist_root_overlap(harness.LIVE), 'live')
                for number in range(1, 5):
                    for key in ['folder', 'data']:
                        p = harness.paths(number)[key]
                        self.assertEqual(harness.checklist_root_overlap(p), f'slot-{number}')
                        self.assertEqual(harness.checklist_root_overlap(p, exclude=(f'slot-{number}',)), 'test-base')
                        self.assertIsNone(harness.checklist_root_overlap(p, exclude=(f'slot-{number}', 'test-base')))
                self.assertEqual(harness.checklist_root_overlap(harness.BASE / 'other'), 'test-base')
                self.assertIsNone(harness.checklist_root_overlap(fixture / 'unrelated'))
                with patch.object(harness, 'LIVE', harness.paths(1)['data']):
                    self.assertEqual(harness.checklist_root_overlap(harness.paths(1)['data']), 'live')
                    self.assertEqual(harness.checklist_root_overlap(harness.paths(1)['data'], exclude=('live',)), 'slot-1')

    def test_slot_commands_refuse_folded_live_aliases_before_actions(self):
        commands = [['create', '--replace'], ['create', '--seed', 'slot:2'], ['start'], ['stop'],
                    ['destroy'], ['check'], ['promote'], ['promote', '--dry-run'], ['status']]
        with test_directory() as directory:
            base = Path(directory).resolve() / 'Café/Library/Application Support/Checklist Test Instances'
            data = base / 'slot-1/data'; data.mkdir(parents=True)
            variants = [Path(str(data).lower()), Path(unicodedata.normalize('NFD', str(data))),
                        Path(unicodedata.normalize('NFD', str(data).lower())) / 'FÛTURE/child']
            for live in variants:
                for command in commands:
                    identity_args = ['--session-id', 'live-root-fixture'] if command[0] == 'create' else []
                    with self.subTest(live=live, command=command), ExitStack() as stack:
                        stack.enter_context(patch.object(harness, 'BASE', base))
                        stack.enter_context(patch.object(harness, 'LIVE', live))
                        stack.enter_context(patch.object(sys, 'argv', ['test_instances.py', *command, '--slot', '1', *identity_args]))
                        actions = [stack.enter_context(patch.object(harness, name))
                                   for name in ['locked', 'run', 'load', 'save', 'trash', 'processes', 'launch_state', 'stage_selection', 'slot_seed']]
                        with self.assertRaisesRegex(ValueError, 'effective live root'): harness.checked(1)
                        with self.assertRaisesRegex(ValueError, 'effective live root'): harness.main()
                        for action in actions: action.assert_not_called()
                        self.assertTrue(data.is_dir())

    def test_shared_path_overlap_vectors(self):
        table = json.loads((harness.REPO / 'Tests/Fixtures/path-overlap-vectors.json').read_text())
        with test_directory() as directory:
            fixture = Path(directory)
            for path in table['directories']: (fixture / path).mkdir(parents=True, exist_ok=True)
            for link in table['symlinks']: (fixture / link['path']).symlink_to(link['target'])
            missing = 'checklist-overlap-' + fixture.name
            def path(value): return fixture / value.replace('{missing}', missing)
            for vector in table['vectors']:
                with self.subTest(vector=vector['id']):
                    if vector.get('requires_firmlink') and not Path('/System/Volumes/Data/Users').exists():
                        self.skipTest('/System/Volumes/Data/Users firmlink alias is absent on this machine.')
                    a, b = path(vector['a']), path(vector['b'])
                    self.assertEqual(harness.paths_overlap(a, b), vector['overlap'])
                    self.assertEqual(harness.paths_overlap(b, a), vector['overlap'])

    def overlaps(self, base, number=1):
        folder = base / f'slot-{number}'
        alias = base.parent / f'live-alias-{number}'
        alias.symlink_to(folder / 'data', target_is_directory=True)
        return [base.parent, base, folder, folder / 'data', folder / 'data/nested', folder / 'other',
                folder / 'data/../data', alias, alias / 'nested']

    def test_checked_reviewer_probe_refuses_every_canonical_overlap(self):
        with test_directory() as directory:
            base = Path(directory).resolve() / 'Library/Application Support/Checklist Test Instances'
            for number in range(1, 5):
                (base / f'slot-{number}/data').mkdir(parents=True)
                for live in self.overlaps(base, number):
                    environment = {'CHECKLIST_DATA_ROOT': str(live)}
                    with self.subTest(slot=number, live=live), patch.object(harness, 'BASE', base), \
                         patch.object(harness, 'LIVE', harness.live_root(environment)):
                        with self.assertRaisesRegex(ValueError, 'effective live root'): harness.checked(number)

    def test_slot_subcommands_refuse_overlap_before_any_action(self):
        commands = [['create', '--replace'], ['create', '--seed', 'slot:2'], ['start'], ['stop'],
                    ['destroy'], ['check'], ['promote'], ['promote', '--dry-run'], ['status']]
        with test_directory() as directory:
            base = Path(directory).resolve() / 'Library/Application Support/Checklist Test Instances'
            data = base / 'slot-1/data'; data.mkdir(parents=True)
            (data / 'live-sentinel').write_bytes(b'never move or modify')
            (data.parent / 'slot.json').write_text(json.dumps({'slot': 1}))
            for live in self.overlaps(base):
                for command in commands:
                    identity_args = ['--session-id', 'live-root-fixture'] if command[0] == 'create' else []
                    with self.subTest(live=live, command=command), ExitStack() as stack:
                        stack.enter_context(patch.object(harness, 'BASE', base))
                        stack.enter_context(patch.object(harness, 'LIVE', live))
                        stack.enter_context(patch.object(sys, 'argv', ['test_instances.py', *command, '--slot', '1', *identity_args]))
                        actions = [stack.enter_context(patch.object(harness, name))
                                   for name in ['run', 'load', 'save', 'trash', 'processes', 'launch_state', 'stage_selection', 'slot_seed']]
                        with self.assertRaisesRegex(ValueError, 'effective live root'): harness.main()
                        for action in actions: action.assert_not_called()
                        self.assertEqual((data / 'live-sentinel').read_bytes(), b'never move or modify')
                        self.assertEqual(json.loads((data.parent / 'slot.json').read_text()), {'slot': 1})
                        self.assertEqual(list(base.glob('.slot-*.lock')), [])

    def test_multislot_commands_preflight_before_locks_or_destination_changes(self):
        commands = [['create', '--slot', '1', '--replace', '--seed', 'slot:2'],
                    ['stop', '--all'], ['destroy', '--all'], ['promote', '--slot', '1'],
                    ['promote', '--slot', '1', '--dry-run']]
        with test_directory() as directory:
            base = Path(directory).resolve() / 'Library/Application Support/Checklist Test Instances'
            (base / 'slot-2/data').mkdir(parents=True)
            for live in self.overlaps(base, 2):
                for command in commands:
                    identity_args = ['--session-id', 'live-root-fixture'] if command[0] == 'create' else []
                    with self.subTest(live=live, command=command), ExitStack() as stack:
                        stack.enter_context(patch.object(harness, 'BASE', base))
                        stack.enter_context(patch.object(harness, 'LIVE', live))
                        stack.enter_context(patch.object(sys, 'argv', ['test_instances.py', *command, *identity_args]))
                        locks = stack.enter_context(patch.object(harness, 'locked'))
                        actions = [stack.enter_context(patch.object(harness, name))
                                   for name in ['create', 'stop', 'destroy', 'promote']]
                        with self.assertRaisesRegex(ValueError, 'effective live root'): harness.main()
                        locks.assert_not_called()
                        for action in actions: action.assert_not_called()
                        self.assertFalse((base / 'slot-1').exists())

    def test_component_siblings_remain_admitted(self):
        with test_directory() as directory:
            support = Path(directory).resolve() / 'Library/Application Support'
            base = support / 'Checklist Test Instances'
            for live in [support / 'Checklist', support / 'Checklist Test Instances2', base / 'slot-10/data']:
                with self.subTest(live=live), patch.object(harness, 'BASE', base), patch.object(harness, 'LIVE', live):
                    self.assertEqual(harness.checked(1), harness.paths(1))
                    with harness.locked(1): self.assertTrue((base / '.slot-1.lock').exists())
                    self.assertFalse((base / '.slot-1.lock').exists())

    def test_override_and_empty_default_match_service_semantics(self):
        self.assertEqual(harness.live_root({}), harness.DEFAULT_LIVE)
        self.assertEqual(harness.live_root({'CHECKLIST_DATA_ROOT': ''}), harness.DEFAULT_LIVE)
        self.assertEqual(harness.live_root({'CHECKLIST_DATA_ROOT': '/custom/live'}), Path('/custom/live'))
        self.assertEqual(harness.paths(1)['data'], harness.BASE / 'slot-1/data')

    def test_parent_aliases_match_store_bootstrap_but_final_entry_is_not_followed(self):
        with test_directory() as directory:
            base = Path(directory).resolve();real = base / 'real';real.mkdir()
            alias = base / 'alias';alias.symlink_to(real)
            self.assertEqual(harness.live_root({'CHECKLIST_DATA_ROOT': str(alias / 'live')}), real / 'live')
            (real / 'live').symlink_to(base / 'another-store')
            self.assertEqual(harness.live_root({'CHECKLIST_DATA_ROOT': str(alias / 'live')}), real / 'live')

    def test_custom_live_root_controls_lookup_restriction_and_provenance(self):
        with test_directory() as directory:
            custom = Path(directory).resolve() / 'configured-live'
            snapshot = custom / 'backups/snapshot-fixture';snapshot.mkdir(parents=True)
            (snapshot / 'manifest.json').write_text('{}')
            with patch.object(harness, 'LIVE', custom):
                self.assertEqual(harness.latest_backup(), snapshot)
                self.assertTrue(harness.is_live_snapshot(snapshot, str(custom)))
                self.assertFalse(harness.is_live_snapshot(harness.DEFAULT_LIVE / 'backups/snapshot-old', str(harness.DEFAULT_LIVE)))
                self.assertFalse(harness.is_live_snapshot(snapshot, str(harness.DEFAULT_LIVE)))
                with self.assertRaisesRegex(ValueError, 'Only completed backups'): harness.snapshot_seed(custom / 'objects', Path('unused'))


class SlotRelayTests(unittest.TestCase):
    def test_create_persists_default_off_and_explicit_synthetic_opt_in(self):
        for allow in [None, False, True]:
            with self.subTest(allow=allow), test_directory() as directory, ExitStack() as stack:
                base = Path(directory).resolve()
                stack.enter_context(patch.object(harness, 'BASE', base / 'slots'))
                harness.BASE.mkdir()
                p = harness.paths(4)
                capture = base / 'capture'
                manifest = {'build_id': 'fixture', 'source_fingerprint': 'a' * 64, 'signing_profile': {}}
                writes = []
                original_save = harness.save
                def save(paths, value):
                    writes.append(dict(value));original_save(paths, value)
                def run(command, **kwargs):
                    if command[0] == 'ditto':
                        info = p['bundle'] / 'Contents/Info.plist';info.parent.mkdir(parents=True)
                        info.write_bytes(plistlib.dumps({'CFBundleIdentifier': 'org.checklist.app'}))
                    else: self.assertEqual(command[0], 'codesign')
                    return subprocess.CompletedProcess(command, 0, '', '')
                for context in [patch.object(harness, 'caller_session', return_value='fixture'),
                                patch.object(harness, 'requested_tickets', return_value=['CL-429']),
                                patch.object(harness, 'stopped'), patch.object(harness, 'mark_qualification'),
                                patch.object(harness, 'stage_selection', return_value=(capture, manifest)),
                                patch.object(harness, 'sign_identity', return_value='-'), patch.object(harness, 'signing_teams'),
                                patch.object(harness, 'run', side_effect=run), patch.object(harness, 'save', side_effect=save),
                                redirect_stdout(io.StringIO())]:
                    stack.enter_context(context)
                arguments = SimpleNamespace(slot=4, seed='empty', replace=False)
                if allow is not None: arguments.allow_synthetic_relays = allow
                harness.create(arguments, p)
                self.assertEqual(len(writes), 2)
                self.assertTrue(all(value['allow_synthetic_relays'] is (allow is True) for value in writes))
                self.assertIs(harness.load(p)['allow_synthetic_relays'], allow is True)
                self.assertEqual(harness.load(p)['tickets'], ['CL-429'])

    def test_status_reports_off_for_legacy_and_invalid_metadata_and_synthetic_for_opt_in(self):
        for configured in [None, False, 'true', True]:
            with self.subTest(configured=configured), test_directory() as directory, ExitStack() as stack:
                base = Path(directory).resolve();stack.enter_context(patch.object(harness, 'BASE', base / 'slots'))
                p = harness.paths(4);p['data'].mkdir(parents=True)
                metadata = {'slot': 4}
                if configured is not None: metadata['allow_synthetic_relays'] = configured
                harness.save(p, metadata)
                for context in [patch.object(harness, 'checked', return_value=p),
                                patch.object(harness, 'launch_state', return_value={'registered': False}),
                                patch.object(harness, 'processes', return_value={'app': [], 'service': [], 'cli': []})]:
                    stack.enter_context(context)
                value = harness.status(4)
                self.assertIs(value['allow_synthetic_relays'], configured is True)
                self.assertEqual(value['slot_relays'], 'synthetic' if configured is True else 'off')

    def test_missing_slot_status_reports_relays_off(self):
        with test_directory() as directory, patch.object(harness, 'BASE', Path(directory) / 'slots'), \
             patch.object(harness, 'launch_state', return_value={'registered': False}), \
             patch.object(harness, 'processes', return_value={'app': [], 'service': [], 'cli': []}):
            p = harness.paths(4)
            with patch.object(harness, 'checked', return_value=p): value = harness.status(4)
            self.assertFalse(value['created']);self.assertFalse(value['allow_synthetic_relays'])
            self.assertEqual(value['slot_relays'], 'off')

    def test_status_reads_the_running_service_relay_state_and_says_when_it_cannot(self):
        listener = lambda **fields: subprocess.CompletedProcess([], 0, stdout=json.dumps({'data': {'native_reply_listener': fields}}))
        cases = [
            ('stopped', [], None, 'off', 'configuration', 'not running'),
            ('reports off', [77], listener(slot_relays='off', state='disabled'), 'off', 'service', None),
            ('reports synthetic', [77], listener(slot_relays='synthetic'), 'synthetic', 'service', None),
            ('older build', [77], listener(claude_relay='running', state='listening'), 'unknown', 'service', 'before CL-429'),
            ('unreadable', [77], subprocess.CompletedProcess([], 1, stdout='not json'), 'unknown', 'service', 'no readable status'),
            ('no reply', [77], subprocess.TimeoutExpired(['checklist'], 10), 'unknown', 'service', 'within 10 seconds')]
        for name, pids, reply, shown, source, note in cases:
            with self.subTest(name), test_directory() as directory, ExitStack() as stack:
                base = Path(directory).resolve();stack.enter_context(patch.object(harness, 'BASE', base / 'slots'))
                p = harness.paths(4);p['data'].mkdir(parents=True)
                harness.save(p, {'slot': 4, 'allow_synthetic_relays': False})
                calls = []
                def run(command, timeout=60, check=True, cwd=None):
                    calls.append(command)
                    if isinstance(reply, BaseException): raise reply
                    return reply
                for context in [patch.object(harness, 'checked', return_value=p), patch.object(harness, 'run', side_effect=run),
                                patch.object(harness, 'launch_state', return_value={'registered': bool(pids)}),
                                patch.object(harness, 'processes', return_value={'app': [], 'service': pids, 'cli': []})]:
                    stack.enter_context(context)
                value = harness.status(4)
                self.assertEqual(value['slot_relays'], shown);self.assertEqual(value['slot_relays_source'], source)
                self.assertEqual(value['slot_relays_configured'], 'off')
                if note is None: self.assertIsNone(value['slot_relays_note'])
                else: self.assertIn(note, value['slot_relays_note'])
                self.assertEqual(calls, [[p['bundle'] / 'Contents/MacOS/checklist', 'service', 'status']] if pids else [])

    def test_status_text_and_json_include_relay_policy(self):
        for mode in ['off', 'synthetic']:
            for options in [[], ['--json']]:
                with self.subTest(mode=mode, options=options), patch.object(sys, 'argv', ['test_instances.py', 'status', '--slot', '4', *options]), \
                     patch.object(harness, 'checked'), \
                     patch.object(harness, 'status', return_value={'slot': 4, 'slot_relays': mode, 'allow_synthetic_relays': mode == 'synthetic'}), \
                     redirect_stdout(io.StringIO()) as output:
                    harness.main()
                    value = json.loads(output.getvalue())[0] if options else json.loads(output.getvalue().removeprefix('Slot 4: '))
                    self.assertEqual(value['slot_relays'], mode)
                    self.assertEqual(value['allow_synthetic_relays'], mode == 'synthetic')


class SeedPathReuseTests(unittest.TestCase):
    def test_opaque_trash_canonical_denial_is_bound_even_when_lstat_succeeds(self):
        with test_directory() as directory:
            base = Path(directory).resolve()
            root = base / 'slot-data'
            root.mkdir()
            opaque = base / 'opaque'
            opaque.mkdir()
            leaf = opaque / 'history'
            leaf.write_text('inert file')
            proof = {'aliases': {}, 'bindings': [], 'directories': {},
                     'trash': [(str(leaf), True, True)]}
            opaque.chmod(0o100)
            try:
                self.assertTrue(stat.S_ISREG(leaf.lstat().st_mode))
                self.assertTrue(harness.receipt_trash_opacity(leaf, True))
                paths = harness.inspect_startup_paths(root, proof)
                self.assertEqual(paths.canonical[opaque], ['denied'])
                self.assertTrue(paths.matches())
            finally:
                opaque.chmod(0o700)
            self.assertFalse(paths.matches())

    @contextmanager
    def created_slot(self, retained=None):
        with test_directory() as directory, ExitStack() as stack:
            base = Path(directory).resolve()
            slots, live, external = base / 'slots', base / 'live', base / 'external'
            slots.mkdir();live.mkdir();external.write_text('outside')
            records = [('attachment', attachment('objects/file')),
                       ('project', {'id': 'project', 'root_path': str(external)})]
            if retained:
                source_data = slots / 'slot-2/data'
                (source_data / 'objects').mkdir(parents=True)
                (source_data / 'objects/file').write_text('managed')
                source = source_data / 'checklist.sqlite'
                store_fixture(source, 2, records)
                writer = stack.enter_context(closing(sqlite3.connect(source)))
                writer.create_collation('checklist_storage_v2', lambda a, b: (a > b) - (a < b))
                if retained == 'wal':
                    writer.execute('PRAGMA journal_mode=WAL')
                    writer.execute('PRAGMA wal_autocheckpoint=0')
                else:
                    writer.execute('PRAGMA journal_mode=PERSIST')
                with writer:
                    writer.execute('INSERT INTO metadata VALUES (?, ?)', ('retained', retained))
                seed = 'slot:2'
            else:
                source, _, _ = SnapshotLogicTests().fixture(base, schema=2, records=records)
                seed = 'backup:' + str(source)
            stage = base / 'stage'
            manifest = {'build_id': 'fixture', 'source_fingerprint': 'b' * 64, 'signing_profile': 'ad-hoc',
                        'inputs': [{'path': harness.SLOT_START_SOURCE}]}
            launch = {'registered': False}
            commands = []
            def run(command, **kwargs):
                commands.append(command)
                if command[0] == 'ditto':
                    contents = command[2] / 'Contents'
                    contents.mkdir(parents=True)
                    (contents / 'Info.plist').write_bytes(plistlib.dumps({}))
                return subprocess.CompletedProcess(command, 0, '', '')
            for context in [patch.multiple(harness, BASE=slots, LIVE=live, DEFAULT_LIVE=live),
                            patch.dict(os.environ, CODEX_THREAD_ID='slot-fixture'),
                            patch.object(harness, 'stage_selection', return_value=(stage, manifest)),
                            patch.object(harness, 'sign_identity', return_value='-'),
                            patch.object(harness, 'require_managed_path_support', return_value=4),
                            patch.object(harness, 'bundle_check', return_value=manifest),
                            patch.object(harness, 'signing_teams'), patch.object(harness, 'service_status'),
                            patch.object(harness, 'launch_state', return_value=launch),
                            patch.object(harness, 'processes', return_value={'app': [], 'service': [], 'cli': []}),
                            patch.object(harness, 'run', side_effect=run), redirect_stdout(io.StringIO())]:
                stack.enter_context(context)
            scan = stack.enter_context(patch.object(harness, 'require_local_paths', wraps=harness.require_local_paths))
            p = harness.checked(1)
            if retained: harness.save(harness.checked(2), {'slot': 2, 'build_id': 'fixture'})
            create = SimpleNamespace(slot=1, replace=False, seed=seed)
            harness.create(create, p)
            self.assertEqual(scan.call_count, 1)
            proof_file = p['folder'] / harness.SEED_PATH_PROOF
            if retained == 'journal':
                self.assertTrue((p['data'] / 'checklist.sqlite-journal').is_file())
                self.assertFalse(proof_file.exists())
            else:
                proof = json.loads(proof_file.read_text())
                self.assertEqual(proof['files']['']['sha256'], harness.sha(p['data'] / 'checklist.sqlite'))
                wal = p['data'] / 'checklist.sqlite-wal'
                if retained == 'wal': self.assertEqual(proof['files']['-wal']['sha256'], harness.sha(wal))
                else: self.assertIsNone(proof['files']['-wal'])
            yield p, scan, external, live, launch, commands

    def test_owned_stopped_slot_reuses_create_inspection(self):
        with self.created_slot() as (p, scan, *_):
            with patch.object(harness.hashlib, 'file_digest', wraps=harness.hashlib.file_digest) as digest:
                harness.start(SimpleNamespace(slot=1, gui=False), p)
            self.assertEqual(digest.call_count, 1)
            self.assertEqual(scan.call_count, 1)
            self.assertEqual(harness.load(p)['start_path_inspection'], 'reused')

    def test_retained_wal_is_reused_only_while_unchanged(self):
        with self.created_slot(retained='wal') as (p, scan, *_):
            harness.start(SimpleNamespace(slot=1, gui=False), p)
            self.assertEqual(scan.call_count, 1)
            self.assertEqual(harness.load(p)['start_path_inspection'], 'reused')
        with self.created_slot(retained='wal') as (p, scan, *_):
            database = p['data'] / 'checklist.sqlite'
            original = harness.sha(database)
            with closing(sqlite3.connect(database)) as writer:
                writer.create_collation('checklist_storage_v2', lambda a, b: (a > b) - (a < b))
                writer.execute('PRAGMA wal_autocheckpoint=0')
                with writer:
                    writer.execute('INSERT INTO metadata VALUES (?, ?)', ('changed', 'only in WAL'))
                self.assertEqual(harness.sha(database), original)
                harness.start(SimpleNamespace(slot=1, gui=False), p)
            self.assertEqual(scan.call_count, 2)
            self.assertEqual(harness.load(p)['start_path_inspection'], 'full')

    def test_database_or_wal_change_at_startup_handoff_rechecks_before_access(self):
        for suffix, boundary in itertools.product(['', '-wal'], ['plist', 'bootstrap']):
            with self.subTest(suffix=suffix, boundary=boundary), self.created_slot(retained='wal') as (p, scan, *_):
                file = p['data'] / ('checklist.sqlite' + suffix)
                def change_stamp():
                    info = file.stat()
                    os.utime(file, ns=(info.st_atime_ns, info.st_mtime_ns + 1_000_000_000))

                original_write = Path.write_bytes
                original_run = harness.run
                original_stamp = file.stat().st_mtime_ns
                def write_bytes(path, data):
                    result = original_write(path, data)
                    if boundary == 'plist' and path == p['folder'] / 'service.plist' and file.stat().st_mtime_ns == original_stamp:
                        change_stamp()
                    return result

                def run(command, **kwargs):
                    result = original_run(command, **kwargs)
                    if command[:2] == ['launchctl', 'bootstrap']:
                        if boundary == 'plist':
                            self.assertEqual(scan.call_count, 2, 'inspection must precede bootstrap')
                        elif file.stat().st_mtime_ns == original_stamp:
                            change_stamp()
                    return result

                def service_status(*args, **kwargs):
                    self.assertEqual(scan.call_count, 2, 'inspection must precede activation')

                with patch.object(Path, 'write_bytes', write_bytes), patch.object(harness, 'run', side_effect=run), \
                     patch.object(harness, 'service_status', side_effect=service_status):
                    harness.start(SimpleNamespace(slot=1, gui=False), p)
                self.assertEqual(harness.load(p)['start_path_inspection'], 'full')

    def test_first_service_access_refuses_stale_reuse_and_starts_after_one_full_scan(self):
        for changed, changes_again in itertools.product(['database', 'wal', 'directory', 'binding'], [False, True]):
            with self.subTest(changed=changed, changes_again=changes_again), self.created_slot(retained='wal') as (
                    p, scan, external, _, _, commands):
                root = p['data']
                targets = {'database': root / 'checklist.sqlite', 'wal': root / 'checklist.sqlite-wal',
                           'directory': root / 'objects', 'binding': external}
                target = targets[changed]
                log = p['folder'] / 'logs/service.stderr.log'
                receipts = []

                def activate(_slot, *, bound, receipt_digest):
                    self.assertEqual(scan.call_count, len(receipts) + 1)
                    receipts.append(receipt_digest)
                    if len(receipts) == 1 or changes_again:
                        if changed == 'binding':
                            target.rename(target.with_name('previous-' + str(len(receipts))))
                            target.write_text('another safe outside file')
                        else:
                            stamp = target.stat()
                            os.utime(target, ns=(stamp.st_atime_ns, stamp.st_mtime_ns + 1_000_000_000))
                        with log.open('a') as stream:
                            stream.write(f'ChecklistService: SLOT_INSPECTION_REFUSED {receipt_digest}: changed at open.\n')
                    harness.slot_inspection_refusal(p, receipt_digest)

                args = SimpleNamespace(slot=1, gui=False)
                with patch.object(harness, 'service_status', side_effect=activate):
                    if changes_again:
                        with self.assertRaisesRegex(harness.SlotInspectionRefused, 'changed at open'):
                            harness.start(args, p)
                    else:
                        harness.start(args, p)

                self.assertEqual(scan.call_count, 2)
                self.assertEqual(len(set(receipts)), 2)
                self.assertEqual([command[1] for command in commands if command[0] == 'launchctl'],
                                 ['bootstrap', 'bootout', 'bootstrap'] + (['bootout'] if changes_again else []))
                metadata = harness.load(p)
                if changes_again:
                    self.assertEqual(metadata['mode'], 'stopped')
                    self.assertNotIn('start_path_inspection', metadata)
                else:
                    self.assertFalse(metadata['first_start_pending'])
                    self.assertEqual(metadata['start_path_inspection'], 'full')

    def test_late_unsafe_seed_does_not_activate_the_new_job(self):
        for change in ['database', 'managed leaf']:
            with self.subTest(change=change), self.created_slot() as (p, scan, _, live, _, commands):
                original_run = harness.run
                def run(command, **kwargs):
                    result = original_run(command, **kwargs)
                    if command[:2] != ['launchctl', 'bootstrap']:
                        return result
                    if change == 'managed leaf':
                        leaf = p['data'] / 'objects/file'
                        leaf.rename(leaf.with_name('previous'))
                        leaf.symlink_to(live / 'objects/file')
                    else:
                        with closing(sqlite3.connect(p['data'] / 'checklist.sqlite')) as db, db:
                            db.create_collation('checklist_storage_v2', lambda a, b: (a > b) - (a < b))
                            record = {'id': 'unsafe', 'output_path': str(live / 'objects/file')}
                            db.execute('INSERT INTO records VALUES (?, ?, ?, ?, ?)',
                                       ('unsafe', None, 'task', 1, json.dumps(record)))
                    return result

                with patch.object(harness, 'run', side_effect=run), \
                     self.assertRaisesRegex(ValueError, 'absolute path outside the destination slot root|through a symlink'):
                    harness.start(SimpleNamespace(slot=1, gui=False), p)
                harness.service_status.assert_not_called()
                self.assertEqual(scan.call_count, 2)
                self.assertEqual([cmd[1] for cmd in commands if cmd[0] == 'launchctl'], ['bootstrap', 'bootout'])
                metadata = harness.load(p)
                self.assertEqual(metadata['mode'], 'stopped')
                self.assertNotIn('start_path_inspection', metadata)

    def test_external_binding_replaced_during_registration_refreshes_receipt(self):
        with self.created_slot() as (p, scan, external, _, _, commands):
            original_run = harness.run
            previous = external.with_name('previous')
            digests = []
            def run(command, **kwargs):
                result = original_run(command, **kwargs)
                if command[:2] == ['launchctl', 'bootstrap']:
                    plist = plistlib.loads(command[-1].read_bytes())
                    digests.append(plist['EnvironmentVariables'][harness.SLOT_START_DIGEST])
                    if not previous.exists():
                        external.rename(previous)
                        external.write_text('new external inode')
                return result

            with patch.object(harness, 'run', side_effect=run):
                harness.start(SimpleNamespace(slot=1, gui=False), p)
            self.assertEqual(scan.call_count, 2)
            self.assertEqual([cmd[1] for cmd in commands if cmd[0] == 'launchctl'], ['bootstrap', 'bootout', 'bootstrap'])
            self.assertEqual(len(set(digests)), 2)
            raw = (p['folder'] / harness.SLOT_START_RECEIPT).read_bytes()
            self.assertEqual(harness.hashlib.sha256(raw).hexdigest(), digests[-1])
            receipt = json.loads(raw)
            observations = harness.base64.b64decode(receipt['observations'])
            self.assertEqual(harness.hashlib.sha256(observations).hexdigest(), receipt['observations_sha256'])
            named = {entry['path']: entry['expected'] for entry in json.loads(observations)['named']}
            self.assertEqual(named[str(external)], harness.seed_named_stamp(external))
            self.assertIn(str(external), {entry['path'] for entry in json.loads(observations)['canonical']})
            self.assertEqual(harness.service_status.call_args.kwargs['receipt_digest'], digests[-1])

    def test_full_scan_retains_directories_through_registration(self):
        for already_changed in (False, True):
            with self.subTest(already_changed=already_changed), self.created_slot() as (p, scan, _, _, _, commands):
                database = p['data'] / 'checklist.sqlite'
                directory = p['data'] / 'objects'
                original = database.stat()
                original_write = Path.write_bytes
                original_run = harness.run
                def change_database():
                    os.utime(database, ns=(original.st_atime_ns, original.st_mtime_ns + 1_000_000_000))

                def write_bytes(path, data):
                    result = original_write(path, data)
                    if not already_changed and path == p['folder'] / 'service.plist' and database.stat().st_mtime_ns == original.st_mtime_ns:
                        change_database()
                    return result

                def run(command, **kwargs):
                    result = original_run(command, **kwargs)
                    if command[:2] == ['launchctl', 'bootstrap']:
                        stamp = directory.stat()
                        os.utime(directory, ns=(stamp.st_atime_ns, stamp.st_mtime_ns + 1_000_000_000))
                    return result

                if already_changed:
                    change_database()
                with patch.object(harness, 'run', side_effect=run), patch.object(Path, 'write_bytes', write_bytes), \
                     self.assertRaisesRegex(ValueError, 'observations changed before activation'):
                    harness.start(SimpleNamespace(slot=1, gui=False), p)
                self.assertEqual(scan.call_count, 2)
                self.assertEqual([cmd[1] for cmd in commands if cmd[0] == 'launchctl'], ['bootstrap', 'bootout'])
                harness.service_status.assert_not_called()

    def test_old_stage_cannot_boot_seeded_slot_with_unverified_receipt(self):
        with self.created_slot() as (p, scan, _, _, _, commands):
            with patch.object(harness, 'bundle_check', return_value={'inputs': []}), \
                 self.assertRaisesRegex(ValueError, 'predates the test-slot startup inspection receipt'):
                harness.start(SimpleNamespace(slot=1, gui=False), p)
            self.assertEqual(scan.call_count, 1)
            self.assertFalse(any(command[:2] == ['launchctl', 'bootstrap'] for command in commands))

    def test_cold_rollback_journal_keeps_full_inspection(self):
        with self.created_slot(retained='journal') as (p, scan, *_):
            harness.start(SimpleNamespace(slot=1, gui=False), p)
            self.assertEqual(scan.call_count, 2)
            self.assertEqual(harness.load(p)['start_path_inspection'], 'full')

    def test_changed_database_wal_owner_or_job_repeats_inspection(self):
        for change in ['database', 'wal', 'hash', 'owner', 'registered', 'proof checksum']:
            with self.subTest(change=change), self.created_slot() as (p, scan, _, _, launch, _), ExitStack() as stack:
                database = p['data'] / 'checklist.sqlite'
                if change == 'database':
                    with closing(sqlite3.connect(database)) as db, db:
                        db.create_collation('checklist_storage_v2', lambda a, b: (a > b) - (a < b))
                        db.execute('INSERT INTO metadata VALUES (?, ?)', ('changed', 'fixture'))
                if change == 'wal':
                    database.with_name('checklist.sqlite-wal').write_bytes(b'')
                if change == 'hash':
                    do_fingerprint = harness.seed_store_files
                    changed = False
                    def different_digest(path, *, hash_bytes=False, allow_journal=False, include_shm=False):
                        nonlocal changed
                        files = do_fingerprint(path, hash_bytes=hash_bytes, allow_journal=allow_journal, include_shm=include_shm)
                        if hash_bytes and not changed:
                            files['']['sha256'] = '0' * 64
                            changed = True
                        return files
                    stack.enter_context(patch.object(harness, 'seed_store_files', side_effect=different_digest))
                if change == 'owner':
                    stack.enter_context(patch.dict(os.environ, CODEX_THREAD_ID='another-fixture'))
                if change == 'registered':
                    launch['registered'] = True
                if change == 'proof checksum':
                    (p['folder'] / harness.SEED_PATH_PROOF).write_bytes(b'{}')
                harness.start(SimpleNamespace(slot=1, gui=False), p)
                self.assertEqual(scan.call_count, 2)
                self.assertEqual(harness.load(p)['start_path_inspection'], 'full')

    def test_changed_local_or_external_alias_still_refuses(self):
        for change in ['managed leaf', 'external binding']:
            with self.subTest(change=change), self.created_slot() as (p, scan, external, live, _, commands):
                if change == 'managed leaf':
                    leaf = p['data'] / 'objects/file'
                    leaf.rename(leaf.with_name('previous'))
                    leaf.symlink_to(live / 'objects/file')
                else:
                    external.rename(external.with_name('previous'))
                    external.symlink_to(live)
                with self.assertRaisesRegex(ValueError, 'symlink|into a Checklist data root'):
                    harness.start(SimpleNamespace(slot=1, gui=False), p)
                self.assertEqual(scan.call_count, 2)
                self.assertFalse(any(command[0] == 'launchctl' for command in commands))


class SlotStartupTests(unittest.TestCase):
    class Clock:
        def __init__(self): self.now = 0; self.sleeps = []
        def monotonic(self): return self.now
        def sleep(self, seconds): self.sleeps.append(seconds);self.now += seconds

    @staticmethod
    def healthy():
        return {'data': {'name': 'Checklist', 'version': '0.1.0', 'capabilities': ['durable_store']}}

    @contextmanager
    def fixture(self, responses, registered=False, environment=None):
        with test_directory() as directory, ExitStack() as stack:
            base = Path(directory).resolve();stack.enter_context(patch.object(harness, 'BASE', base / 'slots'))
            p = harness.checked(4);p['data'].mkdir(parents=True)
            store_fixture(p['data'] / 'checklist.sqlite', 2)
            manifest = {'inputs': [{'path': harness.SLOT_START_SOURCE}]}
            metadata = {'slot': 4, 'stage_path': str(base), 'build_id': 'fixture', 'source_fingerprint': 'fingerprint',
                        'seed': {'kind': 'backup', 'source_root': '/owned/source'}, 'mode': 'headless' if registered else 'stopped'}
            clock = self.Clock();calls = [];commands = [];responses = iter(responses)
            output = io.StringIO();progress = io.StringIO()
            def run(command, **kwargs):
                commands.append(list(map(str, command)))
                if command[0] in ['launchctl', 'open']: return subprocess.CompletedProcess(command, 0, '', '')
                self.assertEqual(command, [p['bundle'] / 'Contents/MacOS/checklist', 'service', 'status'])
                calls.append(kwargs)
                response = next(responses)
                if response == 'timeout':
                    clock.now += kwargs['timeout'];raise subprocess.TimeoutExpired(command, kwargs['timeout'])
                if isinstance(response, subprocess.CompletedProcess): return response
                return subprocess.CompletedProcess(command, 0, json.dumps(response), '')
            for context in [patch.dict(os.environ, environment or {}, clear=True),
                            patch.object(harness, 'load', return_value=metadata), patch.object(harness, 'bundle_check', return_value=manifest),
                            patch.object(harness, 'require_managed_path_support', return_value=4),
                            patch.object(harness, 'launch_state', return_value={'registered': registered}),
                            patch.object(harness, 'processes', return_value={'app': [], 'service': [], 'cli': []}),
                            patch.object(harness, 'run', side_effect=run), patch.object(harness.time, 'monotonic', clock.monotonic),
                            patch.object(harness.time, 'sleep', clock.sleep), redirect_stdout(output), redirect_stderr(progress)]:
                stack.enter_context(context)
            yield p, clock, calls, commands, output, progress

    def test_start_reports_service_refusal_for_only_the_current_receipt(self):
        with self.fixture([self.healthy()]) as (p, _, calls, _, _, _):
            logs = p['folder'] / 'logs'
            logs.mkdir()
            log = logs / 'service.stderr.log'
            log.write_text('ChecklistService: SLOT_INSPECTION_REFUSED old: old failure.\n')
            original_run = harness.run
            def run(command, **kwargs):
                result = original_run(command, **kwargs)
                if command[1:3] == ['service', 'status']:
                    plist = plistlib.loads((p['folder'] / 'service.plist').read_bytes())
                    digest = plist['EnvironmentVariables'][harness.SLOT_START_DIGEST]
                    with log.open('a') as stream:
                        stream.write(f'ChecklistService: SLOT_INSPECTION_REFUSED {digest}: the WAL changed.\n')
                return result
            with patch.object(harness, 'run', side_effect=run), self.assertRaisesRegex(ValueError, 'the WAL changed'):
                harness.start(SimpleNamespace(slot=4, gui=False), p)
            self.assertEqual(len(calls), 1)

    def test_gui_start_passes_appearance_as_app_arguments(self):
        for appearance in ['dark', 'light', None]:
            with self.fixture([self.healthy()]) as (p, clock, calls, commands, output, progress):
                harness.start(SimpleNamespace(slot=4, gui=True, appearance=appearance), p)
                expected = ['open', '-n', str(p['bundle'])]
                if appearance: expected += ['--args', '-ChecklistTestAppearance', appearance]
                self.assertEqual([command for command in commands if command[0] == 'open'], [expected])
                self.assertIn('Slot 4 ready (gui)', output.getvalue())

    def test_start_defaults_relays_off_even_with_ambient_synthetic_opt_in(self):
        with self.fixture([self.healthy()], environment={'CHECKLIST_SLOT_RELAYS': 'synthetic'}) as (p, clock, calls, commands, output, progress):
            harness.start(SimpleNamespace(slot=4, gui=False), p)
            plist = plistlib.loads((p['folder'] / 'service.plist').read_bytes())
            self.assertEqual(plist['EnvironmentVariables']['CHECKLIST_SLOT_RELAYS'], 'off')
            self.assertIs(json.loads((p['folder'] / 'slot.json').read_text())['allow_synthetic_relays'], False)

    def test_start_persists_explicit_relay_opt_in_and_uses_it_on_later_starts(self):
        for from_metadata in [False, True]:
            with self.subTest(from_metadata=from_metadata), self.fixture([self.healthy()]) as (p, clock, calls, commands, output, progress):
                arguments = SimpleNamespace(slot=4, gui=False)
                if from_metadata: harness.load(p)['allow_synthetic_relays'] = True
                else: arguments.allow_synthetic_relays = True
                harness.start(arguments, p)
                plist = plistlib.loads((p['folder'] / 'service.plist').read_bytes())
                self.assertEqual(plist['EnvironmentVariables']['CHECKLIST_SLOT_RELAYS'], 'synthetic')
                self.assertIs(json.loads((p['folder'] / 'slot.json').read_text())['allow_synthetic_relays'], True)

    def test_start_can_explicitly_reset_persisted_relay_opt_in(self):
        with self.fixture([self.healthy()]) as (p, clock, calls, commands, output, progress):
            harness.load(p)['allow_synthetic_relays'] = True
            harness.start(SimpleNamespace(slot=4, gui=False, allow_synthetic_relays=False), p)
            plist = plistlib.loads((p['folder'] / 'service.plist').read_bytes())
            self.assertEqual(plist['EnvironmentVariables']['CHECKLIST_SLOT_RELAYS'], 'off')
            self.assertIs(json.loads((p['folder'] / 'slot.json').read_text())['allow_synthetic_relays'], False)

    def test_start_refuses_relay_policy_change_for_registered_service(self):
        for configured in [False, True]:
            with self.subTest(configured=configured), self.fixture([], registered=True) as (p, clock, calls, commands, output, progress):
                harness.load(p)['allow_synthetic_relays'] = configured
                with self.assertRaisesRegex(ValueError, 'Stop this slot before changing'):
                    harness.start(SimpleNamespace(slot=4, gui=False, allow_synthetic_relays=not configured), p)
                self.assertEqual(commands, []);self.assertEqual(calls, [])
                self.assertIs(harness.load(p)['allow_synthetic_relays'], configured)
                self.assertFalse((p['folder'] / 'service.plist').exists())

    def test_start_timeouts_and_unavailable_then_healthy(self):
        unavailable = subprocess.CompletedProcess([], 1, '', 'Checklist: SERVICE_UNAVAILABLE: not responding')
        responses = ['timeout'] * 4 + [{'data': {'state': 'unavailable'}},
                    {'error': {'code': 'SERVICE_UNAVAILABLE'}}, unavailable, self.healthy()]
        with self.fixture(responses) as (p, clock, calls, commands, output, progress):
            harness.start(SimpleNamespace(slot=4, gui=False), p)
            self.assertEqual(len(calls), 8)
            self.assertTrue(all(0 < call['timeout'] <= 30 and call['check'] is False for call in calls))
            self.assertEqual(sum(command[0] == 'launchctl' for command in commands), 1)
            self.assertIn('Slot 4 ready (headless)', output.getvalue())
            self.assertGreaterEqual(len(progress.getvalue().splitlines()), 2)
            self.assertTrue(all(line.startswith('slot 4: still starting (protected startup), ') and line.endswith(' min')
                                for line in progress.getvalue().splitlines()))

    def test_start_treats_a_transient_empty_reply_as_still_starting(self):
        no_answer = [subprocess.CompletedProcess([], 1, '', 'Checklist: OUTCOME_UNKNOWN: The service outcome is unknown. Start this test slot'),
                     subprocess.CompletedProcess([], 1, '', ''), subprocess.CompletedProcess([], 0, '', None),
                     subprocess.CompletedProcess([], 1, '', 'Checklist: STORAGE_NOT_READY: not ready')]
        with self.fixture(no_answer + [self.healthy()]) as (p, clock, calls, commands, output, progress):
            harness.start(SimpleNamespace(slot=4, gui=False), p)
            self.assertEqual(len(calls), 5)
            self.assertIn('Slot 4 ready (headless)', output.getvalue())

    def test_start_deadline_reports_the_last_real_output(self):
        empty = subprocess.CompletedProcess([], 1, '', 'Checklist: OUTCOME_UNKNOWN: The service outcome is unknown.')
        with self.fixture([empty] * 20, environment={'CHECKLIST_START_DEADLINE_SECONDS': '60'}) as (p, clock, calls, commands, output, progress):
            with self.assertRaises(ValueError) as error:
                harness.start(SimpleNamespace(slot=4, gui=False), p)
            self.assertIn('startup deadline expired after 60 seconds', str(error.exception))
            self.assertIn('exit 1', str(error.exception));self.assertIn('OUTCOME_UNKNOWN', str(error.exception))
            self.assertEqual(clock.now, 60)

    def test_start_real_invalid_reply_still_fails_at_once_with_its_output(self):
        for response in [subprocess.CompletedProcess([], 0, 'not json', ''), subprocess.CompletedProcess([], 1, 'garbage', 'Checklist: failed'),
                         subprocess.CompletedProcess([], 1, '', 'Checklist: STORAGE_RECOVERY_REQUIRED: restore needed')]:
            with self.subTest(response=response), self.fixture([response, self.healthy()]) as (p, clock, calls, commands, output, progress):
                with self.assertRaises(ValueError) as error:
                    harness.start(SimpleNamespace(slot=4, gui=False), p)
                self.assertIn('invalid status', str(error.exception))
                self.assertIn(response.stdout or response.stderr, str(error.exception))
                self.assertEqual(len(calls), 1);self.assertEqual(clock.now, 0)

    def test_start_waits_for_upgrading_and_reports_changed_stage_and_estimate(self):
        details = {'state': 'upgrading', 'stage': 'protected_snapshot', 'estimated_remaining_seconds': 900,
                   'reason': 'store_changed_after_preparation'}
        upgrading = {'error': {'code': 'STORAGE_UPGRADING', 'details': details}}
        final = {'data': dict(details, stage='final_migration', estimated_remaining_seconds=30)}
        with self.fixture([upgrading, upgrading, final, self.healthy()]) as (p, clock, calls, commands, output, progress):
            harness.start(SimpleNamespace(slot=4, gui=False), p)
            self.assertEqual(len(calls), 4)
            self.assertEqual(progress.getvalue().count('protected_snapshot'), 1)
            for text in ['estimated remaining 900s', 'store_changed_after_preparation', 'final_migration', 'estimated remaining 30s']:
                self.assertIn(text, progress.getvalue())
            self.assertIn('Slot 4 ready', output.getvalue())

    def test_recovery_definite_errors_and_invalid_health_fail_immediately(self):
        healthy = self.healthy()
        for payload in [{'state': 'recovery_required'}, {'data': {'state': 'recovery_required'}},
                        {'state': 'failed', 'data': {'state': 'unavailable'}}, {'data': {'state': 'failed'}},
                        {'error': {'code': 'STORAGE_ERROR'}}, {'data': {'error': 'failure'}}, {}, None,
                        subprocess.CompletedProcess([], 0, 'not json', ''),
                        subprocess.CompletedProcess([], 1, json.dumps(healthy), '')]:
            with self.subTest(payload=payload), self.fixture([payload]) as (p, clock, calls, commands, output, progress):
                with self.assertRaises(ValueError): harness.start(SimpleNamespace(slot=4, gui=False), p)
                self.assertEqual(len(calls), 1);self.assertEqual(clock.now, 0)
                self.assertEqual(progress.getvalue(), '');self.assertNotIn('ready', output.getvalue())

    def test_deadline_caps_last_call_and_preserves_protected_startup(self):
        with self.fixture(['timeout'] * 3, environment={'CHECKLIST_START_DEADLINE_SECONDS': '61'}) as (p, clock, calls, commands, output, progress):
            with self.assertRaises(ValueError) as error: harness.start(SimpleNamespace(slot=4, gui=False), p)
            self.assertEqual(clock.now, 61);self.assertEqual([call['timeout'] for call in calls], [30, 26])
            message = str(error.exception)
            for text in ['61 seconds', 'slot service keeps running its protected startup', 'start --slot 4',
                         'status --slot 4', 'destroying the slot during a protected snapshot discards that work']:
                self.assertIn(text, message)
            self.assertTrue(p['folder'].exists());self.assertTrue((p['folder'] / 'service.plist').exists())
            self.assertEqual(sum(command[0] == 'launchctl' for command in commands), 1)

    def test_invalid_start_deadline_refuses_before_bootstrap(self):
        for value in ['', 'bad', 'nan', 'inf', '-inf', '0', '-1', '59']:
            with self.subTest(value=value), self.fixture([], environment={'CHECKLIST_START_DEADLINE_SECONDS': value}) as (p, clock, calls, commands, output, progress):
                with self.assertRaisesRegex(ValueError, 'CHECKLIST_START_DEADLINE_SECONDS'):
                    harness.start(SimpleNamespace(slot=4, gui=False), p)
                self.assertEqual(commands, []);self.assertEqual(clock.now, 0)
                self.assertFalse((p['folder'] / 'service.plist').exists())

    def test_start_deadline_default_and_valid_override(self):
        for environment, expected in [({}, 2700), ({'CHECKLIST_START_DEADLINE_SECONDS': '60'}, 60),
                                      ({'CHECKLIST_START_DEADLINE_SECONDS': '120.5'}, 120.5)]:
            with self.subTest(environment=environment), patch.dict(os.environ, environment, clear=True):
                self.assertEqual(harness.start_deadline_seconds(), expected)

    def test_already_started_slot_only_waits_for_health(self):
        with self.fixture(['timeout', self.healthy()], registered=True) as (p, clock, calls, commands, output, progress):
            harness.start(SimpleNamespace(slot=4, gui=False), p)
            self.assertEqual(len(calls), 2)
            self.assertFalse(any(command[0] in ['launchctl', 'open'] for command in commands))
            self.assertFalse((p['folder'] / 'service.plist').exists())
            self.assertIn('Slot 4 ready (headless)', output.getvalue())

    def test_only_first_fresh_live_copy_start_publishes_bound_measurement(self):
        with self.fixture(['timeout', self.healthy(), self.healthy()]) as (p, clock, calls, commands, output, progress):
            metadata = harness.load(p)
            metadata['first_start_pending'] = True
            metadata['seed'].update(live_snapshot=True, source_hash='manifest-digest',
                                    before_start={'schema': 3, 'identity': {'logical_store_id': 'store'}})
            with patch.object(harness, 'bundle_check', return_value={'source_fingerprint': 'fingerprint', 'inputs': [{'path': harness.SLOT_START_SOURCE}]}), \
                 patch.object(harness, 'sha', return_value='service-digest'), patch.object(harness, 'storage_schema', return_value=4), \
                 patch.object(harness, 'host_load', return_value='{ 1 2 3 }'):
                harness.start(SimpleNamespace(slot=4, gui=False), p)
                measurement = json.loads((p['folder'] / 'offline-measurement.json').read_text())
                harness.start(SimpleNamespace(slot=4, gui=False), p)
            self.assertEqual(measurement['launch_to_healthy_seconds'], 35)
            self.assertEqual(measurement['service_sha256'], 'service-digest')
            self.assertEqual(measurement['source_schema'], 3)
            self.assertEqual(measurement['target_schema'], 4)
            self.assertEqual(measurement['load_start'], '{ 1 2 3 }')
            self.assertEqual(json.loads((p['folder'] / 'offline-measurement.json').read_text()), measurement)
            self.assertFalse(metadata['first_start_pending'])

    def test_start_records_real_phase_times(self):
        with self.fixture(['timeout', self.healthy()]) as (p, clock, calls, commands, output, progress):
            harness.start(SimpleNamespace(slot=4, gui=False), p)
            saved = json.loads((p['folder'] / 'slot.json').read_text())
            self.assertEqual(saved['start_timing']['phases_seconds']['launch_to_healthy'], 35)
            self.assertEqual(saved['start_timing']['wall_seconds'], 35)
            self.assertNotIn('offline_measurement', saved)

    def test_check_waits_before_smoke_and_keeps_other_command_bounds(self):
        with self.fixture(['timeout'] * 3 + [self.healthy()]) as (p, clock, calls, commands, output, progress):
            waiting_run = harness.run;other_calls = []
            def run(command, **kwargs):
                if command[1:3] == ['service', 'status']: return waiting_run(command, **kwargs)
                other_calls.append((command, kwargs));return subprocess.CompletedProcess(command, 0, 'smoke passed\n', '')
            with patch.object(harness, 'run', side_effect=run), patch.object(harness, 'database_observation', return_value={'quick_check': 'ok'}):
                harness.check(p)
            self.assertEqual(len(calls), 4);self.assertTrue(all(call['timeout'] <= 30 for call in calls))
            self.assertEqual(len(other_calls), 2);self.assertTrue(all(kwargs['timeout'] == 360 for _, kwargs in other_calls))
            saved = json.loads((p['folder'] / 'slot.json').read_text())
            self.assertTrue(saved['checks']['passed']);self.assertEqual(len(saved['checks']['results']), 3)

    def test_check_stops_before_mcp_on_definite_startup_failure(self):
        with self.fixture([{'data': {'state': 'recovery_required'}}]) as (p, clock, calls, commands, output, progress):
            waiting_run = harness.run;other_calls = []
            def run(command, **kwargs):
                if command[1:3] == ['service', 'status']: return waiting_run(command, **kwargs)
                other_calls.append(command);return subprocess.CompletedProcess(command, 0, '', '')
            with patch.object(harness, 'run', side_effect=run), self.assertRaisesRegex(ValueError, 'Slot checks failed'):
                harness.check(p)
            self.assertEqual(len(other_calls), 1);self.assertEqual(len(calls), 1);self.assertEqual(clock.now, 0)
            self.assertFalse(json.loads((p['folder'] / 'slot.json').read_text())['checks']['passed'])


class UpgradeInstallScriptTests(unittest.TestCase):
    def test_preparation_finishes_before_stop_and_failure_never_reaches_stop(self):
        script = (harness.REPO / 'script/build_and_run.sh').read_text()
        start = script.index('# Complete the protected copy and rehearsal')
        end = script.index('# Installed verification is mandatory', start)
        self.assertLess(end, script.index('script/install_recovery.py', end))
        block = script[start:end]
        with test_directory() as directory:
            base = Path(directory).resolve();incoming = base / 'incoming.app'
            service = incoming / 'Contents/MacOS/ChecklistService';service.parent.mkdir(parents=True)
            service.write_text('#!' + sys.executable + '\n' + """import json,os,sys
assert sys.argv[1:]==['--prepare-upgrade']
with open(os.environ['UPGRADE_TRACE'],'a') as output:output.write('prepare\\n')
print(os.environ['UPGRADE_RECEIPT'])
raise SystemExit(int(os.environ.get('UPGRADE_EXIT','0')))
""")
            service.chmod(0o755);trace = base / 'trace'
            good = {'needs_upgrade': False, 'prepared': False, 'expected_offline_seconds': 90}
            for receipt, code, succeeds in [(good, 0, True), (good, 1, False),
                                             (dict(good, expected_offline_seconds='90'), 0, False),
                                             (dict(good, prepared=1), 0, False)]:
                with self.subTest(receipt=receipt, code=code):
                    trace.write_text('')
                    environment = dict(os.environ, INCOMING=str(incoming), SOURCE=str(harness.REPO), CAPTURE_DIR=str(base), OFFLINE_MEASUREMENT='', UPGRADE_TRACE=str(trace),
                                       UPGRADE_RECEIPT=json.dumps(receipt), UPGRADE_EXIT=str(code))
                    result = subprocess.run(['bash', '-c', 'set -euo pipefail\n' + block + '\nprintf "stop\\n" >> "$UPGRADE_TRACE"'],
                                            env=environment, text=True, capture_output=True)
                    self.assertEqual(result.returncode == 0, succeeds, result.stderr)
                    self.assertEqual(trace.read_text().splitlines(), ['prepare', 'stop'] if succeeds else ['prepare'])
                    if succeeds:
                        self.assertIn('Expected service offline window: about 90 s', result.stdout)
                        self.assertIn('no store upgrade is required (startup estimate)', result.stdout)

    def test_upgrade_measurement_is_printed_before_stop_and_missing_measurement_refuses(self):
        script = (harness.REPO / 'script/build_and_run.sh').read_text()
        start = script.index('# Complete the protected copy and rehearsal')
        block = script[start:script.index('# Installed verification is mandatory', start)]
        with test_directory() as directory:
            base = Path(directory).resolve();service = base / 'incoming.app/Contents/MacOS/ChecklistService'
            service.parent.mkdir(parents=True)
            service.write_text('#!' + sys.executable + '\nimport os\nprint(os.environ["UPGRADE_RECEIPT"])\n')
            service.chmod(0o755)
            (base / 'capture-manifest.json').write_text(json.dumps({'source_fingerprint': 'fingerprint'}))
            receipt = {'needs_upgrade': True, 'prepared': True, 'expected_offline_seconds': 90,
                       'source_schema': 3, 'target_schema': 4, 'source_root': '/live', 'logical_store_id': 'store'}
            measurement = dict(receipt, format=1, kind='checklist-owned-copy-startup', first_start=True, live_snapshot=True,
                               source_fingerprint='fingerprint', service_sha256=harness.sha(service),
                               launch_to_healthy_seconds=32, measured_at_unix=harness.time.time(), load_start='{ 4 5 6 }')
            path = base / 'measurement.json';path.write_text(json.dumps(measurement))
            for supplied in ['', str(path)]:
                environment = dict(os.environ, INCOMING=str(service.parents[2]), SOURCE=str(harness.REPO), CAPTURE_DIR=str(base),
                                   OFFLINE_MEASUREMENT=supplied, UPGRADE_RECEIPT=json.dumps(receipt))
                result = subprocess.run(['bash', '-c', 'set -euo pipefail\n' + block + '\necho stop'],
                                        env=environment, text=True, capture_output=True)
                self.assertEqual(result.returncode == 0, bool(supplied), result.stderr)
                if supplied:
                    self.assertLess(result.stdout.index('measured copy first startup 32.000 s'), result.stdout.index('\nstop'))
                    self.assertIn('about 50 s', result.stdout)
                else: self.assertNotIn('\nstop', result.stdout)

    def test_install_modes_dispatch_recovery_before_install_receipts_and_hooks(self):
        script = (harness.REPO / 'script/build_and_run.sh').read_text()
        start = script.index('# Installed verification is mandatory')
        end = script.index('phase stop install', start)
        for later in ('last-install.json', 'script/install_skill.py', 'script/retire_old_bundles.py'):
            self.assertLess(end, script.index(later, end))
        fake = 'set -euo pipefail\npython3() { printf "%s\\n" "$@"; return "$RESULT"; }\n'
        for mode in ('--install-stage', '--verify', '--install', 'run', '--debug', '--logs', '--telemetry'):
            for exit_code in (0, 1):
                with self.subTest(mode=mode, exit_code=exit_code):
                    result = subprocess.run(['bash', '-c', fake + script[start:end] + 'echo publish'],
                                            env=dict(os.environ, MODE=mode, ROOT_DIR='/fixture root', DEST='/fixture/app',
                                                     INCOMING='/fixture/new', PREVIOUS='/fixture/previous', REJECTED='/fixture/rejected',
                                                     INSTALL_STARTED='100', UPGRADE_PREPARATION='{"needs_upgrade": false}',
                                                     RESULT=str(exit_code), PUBLICATION_FD='9'),
                                            text=True, capture_output=True, timeout=10)
                    self.assertEqual(result.returncode, exit_code, result.stderr)
                    output = result.stdout.splitlines()
                    self.assertEqual(output[:8], ['/fixture root/script/install_recovery.py', '/fixture root',
                                                  '/fixture/app', '/fixture/new', '/fixture/previous', '/fixture/rejected',
                                                  '{"needs_upgrade": false}', '100'])
                    self.assertEqual('--replace-only' in output, mode in ('--debug', '--logs', '--telemetry'))
                    self.assertEqual('publish' in output, exit_code == 0)


class InstalledVerificationTests(unittest.TestCase):
    def setUp(self):
        # Startup timing fixtures use an imaginary bundle; exact metadata checks
        # have real temporary bundle fixtures in test_version.py.
        metadata = patch.object(verify_install, 'verify_bundle', return_value=self.status()['data'])
        metadata.start();self.addCleanup(metadata.stop)

    def status(self):
        return {'data': {'name': 'Checklist', 'version': '0.0.1.1', 'build_id': '0123456789abcdef', 'build_number': 118, 'capabilities': ['durable_store']}}

    class Clock:
        def __init__(self): self.now = 0; self.sleeps = []
        def monotonic(self): return self.now
        def sleep(self, seconds): self.sleeps.append(seconds); self.now += seconds

    def assert_safe_guidance(self, text):
        self.assertIn('installed bundle and the store were kept', text)
        self.assertIn('checklist service status', text)
        self.assertIn('service log', text)
        self.assertIn('restore of its protected pre-upgrade generation', text)
        self.assertIn('not the previous bundle', text)
        self.assertNotIn('bundle rollback only', text)

    def test_zero_exit_recovery_error_and_malformed_status_are_immediate_failures(self):
        target = Path('/synthetic/Checklist.app');paths = [str(target / 'Contents/MacOS/ChecklistApp')]
        for payload in [dict(self.status(), error={}), {'data': dict(self.status()['data'], state='recovery_required')},
                        dict(self.status(), state='recovery_required'),
                        {'data': dict(self.status()['data'], state='failed')}, {'data': {'error': 'failure'}}, {}, None]:
            with self.subTest(payload=payload):
                clock = self.Clock();calls = []
                response = subprocess.CompletedProcess([], 0, stdout=json.dumps(payload))
                def runner(*args, **kwargs): calls.append(kwargs);return response
                with self.assertRaises(ValueError):
                    verify_install.verify(target, paths, runner, clock=clock.monotonic, sleep=clock.sleep)
                self.assertEqual(len(calls), 1);self.assertEqual(clock.now, 0)
        for response in [subprocess.CompletedProcess([], 0, stdout='not json'), subprocess.CompletedProcess([], 1, stdout=json.dumps(self.status()))]:
            with self.assertRaises(ValueError): verify_install.verify(target, paths, lambda *a, **k: response)

    def test_first_start_timeouts_and_unavailable_then_healthy(self):
        target = Path('/synthetic/Checklist.app');clock = self.Clock();timeouts = [];progress = []
        responses = iter(['timeout'] * 4 + [
            {'data': {'state': 'unavailable'}}, {'error': {'code': 'SERVICE_UNAVAILABLE'}}, self.status()])
        def runner(command, **kwargs):
            self.assertEqual(command, [str(target / 'Contents/MacOS/checklist'), 'service', 'status'])
            timeouts.append(kwargs['timeout']);response = next(responses)
            if response == 'timeout':
                clock.now += kwargs['timeout']
                raise subprocess.TimeoutExpired(command, kwargs['timeout'])
            return subprocess.CompletedProcess(command, 0, stdout=json.dumps(response))
        result = verify_install.verify(target, [str(target / 'Contents/MacOS/ChecklistApp')], runner,
                                       clock=clock.monotonic, sleep=clock.sleep, progress=progress.append)
        self.assertEqual(result['service_state'], 'healthy');self.assertEqual(len(timeouts), 7)
        self.assertTrue(all(0 < value <= 30 for value in timeouts))
        self.assertGreaterEqual(len(progress), 2);self.assertTrue(all('still starting' in line for line in progress))

    def test_upgrading_replies_wait_and_report_stage_estimate_and_fallback_reason(self):
        target = Path('/synthetic/Checklist.app');clock = self.Clock();progress = []
        details = {'state': 'upgrading', 'stage': 'protected_snapshot', 'estimated_remaining_seconds': 900,
                   'reason': 'store_changed_after_preparation'}
        responses = iter([{'error': {'code': 'STORAGE_UPGRADING', 'details': details}},
                          {'data': dict(details, stage='final_migration', estimated_remaining_seconds=30)}, self.status()])
        def runner(command, **kwargs):
            payload = next(responses)
            return subprocess.CompletedProcess(command, 1 if 'error' in payload else 0, stdout=json.dumps(payload))
        result = verify_install.verify(target, [str(target / 'Contents/MacOS/ChecklistApp')], runner,
                                       clock=clock.monotonic, sleep=clock.sleep, progress=progress.append)
        self.assertEqual(result['service_state'], 'healthy')
        self.assertEqual(clock.now, 10)
        for text in ['protected_snapshot', 'estimated remaining 900s', 'store_changed_after_preparation',
                     'final_migration', 'estimated remaining 30s']:
            self.assertIn(text, '\n'.join(progress))

    def test_deadline_expires_with_safe_guidance_and_caps_last_call(self):
        target = Path('/synthetic/Checklist.app');clock = self.Clock();timeouts = []
        def runner(command, **kwargs):
            timeouts.append(kwargs['timeout']);clock.now += kwargs['timeout']
            raise subprocess.TimeoutExpired(command, kwargs['timeout'])
        with patch.dict(os.environ, {'CHECKLIST_VERIFY_DEADLINE_SECONDS': '61'}):
            with self.assertRaises(ValueError) as error:
                verify_install.verify(target, [str(target / 'Contents/MacOS/ChecklistApp')], runner,
                                      clock=clock.monotonic, sleep=clock.sleep, progress=lambda line: None)
        self.assertEqual(clock.now, 61);self.assertEqual(timeouts, [30, 26])
        self.assertIn('61 seconds', str(error.exception));self.assert_safe_guidance(str(error.exception))

    def test_transient_empty_reply_then_healthy_passes(self):
        target = Path('/synthetic/Checklist.app');clock = self.Clock()
        replies = iter([subprocess.CompletedProcess([], 1, '', 'Checklist: OUTCOME_UNKNOWN: The service outcome is unknown.'),
                        subprocess.CompletedProcess([], 1, '', ''), subprocess.CompletedProcess([], 0, '', None),
                        subprocess.CompletedProcess([], 0, json.dumps(self.status()), '')])
        result = verify_install.verify(target, [str(target / 'Contents/MacOS/ChecklistApp')], lambda *a, **k: next(replies),
                                       clock=clock.monotonic, sleep=clock.sleep, progress=lambda line: None)
        self.assertEqual(result['service_state'], 'healthy');self.assertEqual(clock.sleeps, [5, 5, 5])

    def test_deadline_reports_the_last_real_status_output(self):
        target = Path('/synthetic/Checklist.app');clock = self.Clock()
        response = subprocess.CompletedProcess([], 1, '', 'Checklist: OUTCOME_UNKNOWN: The service outcome is unknown.')
        with patch.dict(os.environ, {'CHECKLIST_VERIFY_DEADLINE_SECONDS': '60'}), self.assertRaises(ValueError) as error:
            verify_install.verify(target, [str(target / 'Contents/MacOS/ChecklistApp')], lambda *a, **k: response,
                                  clock=clock.monotonic, sleep=clock.sleep, progress=lambda line: None)
        self.assertIn('deadline expired', str(error.exception));self.assertIn('exit 1', str(error.exception))
        self.assertIn('OUTCOME_UNKNOWN', str(error.exception));self.assert_safe_guidance(str(error.exception))
        self.assertEqual(clock.now, 60)

    def test_real_invalid_reply_fails_at_once_and_names_its_output(self):
        target = Path('/synthetic/Checklist.app')
        for response in [subprocess.CompletedProcess([], 0, 'not json', ''), subprocess.CompletedProcess([], 1, 'garbage', 'Checklist: failed'),
                         subprocess.CompletedProcess([], 1, '', 'Checklist: STORAGE_RECOVERY_REQUIRED: restore needed')]:
            with self.subTest(response=response):
                clock = self.Clock()
                with self.assertRaises(ValueError) as error:
                    verify_install.verify(target, [str(target / 'Contents/MacOS/ChecklistApp')], lambda *a, **k: response,
                                          clock=clock.monotonic, sleep=clock.sleep, progress=lambda line: None)
                self.assertIn('invalid status', str(error.exception))
                self.assertIn(response.stdout or response.stderr, str(error.exception));self.assertEqual(clock.now, 0)

    def test_unavailable_waits_to_minimum_deadline_and_default_is_45_minutes(self):
        target = Path('/synthetic/Checklist.app');paths = [str(target / 'Contents/MacOS/ChecklistApp')]
        for environment, expected in [({'CHECKLIST_VERIFY_DEADLINE_SECONDS': '1'}, 60), ({}, 2700)]:
            with self.subTest(environment=environment), patch.dict(os.environ, environment, clear=True):
                clock = self.Clock()
                response = subprocess.CompletedProcess([], 1, stdout='', stderr='Checklist: SERVICE_UNAVAILABLE: not responding')
                with self.assertRaises(ValueError):
                    verify_install.verify(target, paths, lambda *a, **k: response,
                                          clock=clock.monotonic, sleep=clock.sleep, progress=lambda line: None)
                self.assertEqual(clock.now, expected)

    def test_installed_process_disappearing_during_startup_fails_without_another_call(self):
        target = Path('/synthetic/Checklist.app');clock = self.Clock()
        with patch.object(verify_install, 'executable_paths', side_effect=[iter([str(target / 'Contents/MacOS/ChecklistApp')]), iter([])]), \
             patch.object(verify_install.subprocess, 'run', side_effect=subprocess.TimeoutExpired('status', 30)) as runner:
            with self.assertRaisesRegex(ValueError, 'exact installed Checklist app process'):
                verify_install.verify(target, runner=runner, clock=clock.monotonic, sleep=clock.sleep)
            self.assertEqual(runner.call_count, 1)

    def test_guidance_names_only_newest_completed_snapshot_created_since_install(self):
        with test_directory() as directory:
            data = Path(directory);snapshots = []
            for name in ['old', 'middle', 'latest', 'incomplete']:
                snapshot = data / 'backups' / ('snapshot-' + name);snapshot.mkdir(parents=True)
                if name != 'incomplete': (snapshot / 'manifest.json').write_text('{}')
                snapshots.append(snapshot)
            started = snapshots[0].stat().st_birthtime + 0.000001
            # Give the two completed new snapshots deterministic creation times.
            original = Path.stat
            def metadata(path, *args, **kwargs):
                if path in snapshots:
                    return SimpleNamespace(st_mode=original(path, *args, **kwargs).st_mode,
                                           st_birthtime=[started - 10, started + 10, started + 20, started + 30][snapshots.index(path)])
                return original(path, *args, **kwargs)
            with patch.object(Path, 'stat', metadata):
                guidance = verify_install.failure_guidance(started, data_root=data)
            self.assert_safe_guidance(guidance);self.assertIn(str(snapshots[2]), guidance)
            for snapshot in [snapshots[0], snapshots[1], snapshots[3]]: self.assertNotIn(str(snapshot), guidance)

    def test_exact_installed_process_and_healthy_service_are_both_required(self):
        target = Path('/Applications/Checklist.app')
        with patch.object(verify_install.subprocess, 'run') as run:
            with self.assertRaises(ValueError): verify_install.verify(target, ['/test-slot/Checklist Test 1.app/Contents/MacOS/ChecklistApp'], run)
            run.assert_not_called()
        response = subprocess.CompletedProcess([], 0, stdout=json.dumps(self.status()))
        result = verify_install.verify(target, [str(target / 'Contents/MacOS/ChecklistApp')], lambda *a, **k: response)
        self.assertEqual(result['service_state'], 'healthy')

    def test_promotion_never_reports_success_after_installed_verification_failure(self):
        selected = {'build_id': 'build', 'source_fingerprint': 'fingerprint', 'stage_path': '/synthetic/stage', 'seed': {'kind': 'empty'}}
        with test_directory() as directory, patch.object(harness, 'BASE', Path(directory).resolve()), \
             patch.object(publication, 'publication_path', return_value=Path(directory) / 'publication.lock'), \
             patch.object(harness, 'load', return_value=selected), patch.object(harness, 'bundle_check'), \
             patch.object(harness, 'promotion_gates', return_value={'selected_build_check': True, 'live_snapshot_check_same_build': True}), \
             patch.object(harness.subprocess, 'run', side_effect=subprocess.CalledProcessError(1, 'stub installed verification')):
            output = io.StringIO()
            with redirect_stdout(output), self.assertRaises(ValueError) as error:
                harness.promote(SimpleNamespace(dry_run=False), harness.checked(1))
            self.assertIn('installer output for the verification and recovery outcome', str(error.exception))
            self.assertNotIn('Promoted build', output.getvalue())
            with publication.publication_lock('fixture after failed promotion', timeout=0):
                pass

    def test_promotion_holds_publication_lock_and_passes_it_only_to_real_dispatch(self):
        selected = {'build_id': 'build', 'source_fingerprint': 'fingerprint',
                    'stage_path': '/synthetic/stage', 'seed': {'kind': 'empty'}}
        gates = {'selected_build_check': True, 'live_snapshot_check_same_build': True}
        observed = []

        def dispatch(command, *, check, pass_fds, env):
            self.assertEqual(command[1:], ['--install-stage', selected['stage_path']])
            self.assertTrue(check)
            fd, = pass_fds
            self.assertEqual(env[publication.INHERITED_FD], str(fd))
            publication.borrow(fd, publication.publication_path())
            with self.assertRaisesRegex(publication.PublicationBusy, 'test slot promote'):
                with publication.publication_lock('fixture contender', timeout=0):
                    self.fail('publication lock was free during promotion')
            observed.append(fd)

        with test_directory() as directory:
            lock = Path(directory) / 'publication.lock'
            with patch.object(harness, 'BASE', Path(directory).resolve()), \
                 patch.object(harness, 'load', return_value=selected), patch.object(harness, 'bundle_check'), \
                 patch.object(harness, 'promotion_gates', return_value=gates), \
                 patch.object(publication, 'publication_path', return_value=lock), \
                 patch.object(harness.subprocess, 'run', side_effect=dispatch), redirect_stdout(io.StringIO()):
                harness.promote(SimpleNamespace(dry_run=True), harness.checked(1))
                self.assertFalse(lock.exists())
                harness.promote(SimpleNamespace(dry_run=False), harness.checked(1))
                self.assertEqual(len(observed), 1)
                with publication.publication_lock('fixture after promotion', timeout=0):
                    pass


if __name__ == '__main__':
    unittest.main()
