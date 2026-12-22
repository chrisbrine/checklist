"""Bundle retirement checks use only temporary applications and Trash folders."""
import ast
from contextlib import redirect_stderr, redirect_stdout
import importlib.util
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch


REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(REPO / 'script'))
import publication_lock as publication

SCRIPT = REPO / 'script/retire_old_bundles.py'
spec = importlib.util.spec_from_file_location('retire_old_bundles', SCRIPT)
retirement = importlib.util.module_from_spec(spec)
spec.loader.exec_module(retirement)


def mount_warning(mount='/Volumes/.timemachine/server._smb._tcp.local./7036094A/TimeMachine', device=0x36000017,
                  kind='smbfs'):
    """What lsof 4.91 on macOS 27 writes for a mount that refuses stat() (CL-815)."""
    return (f"lsof: WARNING: can't stat() {kind} file system {mount}\n"
            '      Output information may be incomplete.\n'
            f'      assuming "dev={device:x}" from mount table\n')


class RetireOldBundlesTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name).resolve()
        self.lock = self.root / 'publication.lock'
        location = patch.object(publication, 'publication_path', return_value=self.lock)
        location.start(); self.addCleanup(location.stop)
        self.fixture_script = self.root / SCRIPT.name
        shutil.copyfile(SCRIPT, self.fixture_script)
        helper = (SCRIPT.parent / 'publication_lock.py').read_text().replace(
            "Path.home() / 'Library/Caches/ChecklistQualification/.checklist-publication.lock'",
            f'Path({str(self.lock)!r})')
        (self.root / 'publication_lock.py').write_text(helper)
        self.applications = self.root / 'Applications';self.applications.mkdir()
        self.trash = self.root / 'Trash';self.trash.mkdir()
        self.environment = dict(os.environ, CHECKLIST_TRASH_DIR=str(self.trash))
        self.env_patch = patch.dict(os.environ, {'CHECKLIST_TRASH_DIR': str(self.trash)})
        self.env_patch.start();self.addCleanup(self.env_patch.stop)

    def bundle(self, name, contents=b'fixture'):
        bundle = self.applications / name
        bundle.mkdir();(bundle / 'payload').write_bytes(contents)
        return bundle

    def run_script(self, *arguments):
        return subprocess.run([sys.executable, '-B', str(self.fixture_script), '--applications-root', str(self.applications), *arguments],
                              env=self.environment, capture_output=True, text=True)

    def test_after_install_moves_older_copies_and_reports_each_decision_and_size(self):
        moved = [self.bundle(name) for name in [
            '.Checklist-previous-20261019T010000Z-10.app', '.Checklist-rejected-20261019T020000Z-11.app',
            '.Checklist-snapshot-old.app', '.Checklist-qualification-old.app']]
        keep = self.bundle('.Checklist-previous-20261020T010000Z-20.app')
        later = self.bundle('.Checklist-previous-20261021T010000Z-30.app')
        incoming = self.bundle('.Checklist-incoming-20261020T020000Z-25.app')
        installed = self.bundle('Checklist.app')
        unrelated = self.bundle('Other.app')
        result = self.run_script('--after-install', '--keep', str(keep))
        self.assertEqual(result.returncode, 0, result.stderr)
        for bundle in moved:
            self.assertFalse(bundle.exists());self.assertIn('moved: ' + str(bundle), result.stdout)
            destinations = list(self.trash.glob(bundle.stem + '-*.app'))
            self.assertEqual(len(destinations), 1);self.assertEqual((destinations[0] / 'payload').read_bytes(), b'fixture')
            self.assertIn(str(destinations[0]), result.stdout)
        for bundle in [keep, later]:
            self.assertTrue(bundle.is_dir());self.assertIn('kept: ' + str(bundle), result.stdout)
        self.assertIn('immediate previous bundle', result.stdout)
        self.assertIn('later concurrent install', result.stdout)
        self.assertIn('skipped: ' + str(incoming), result.stdout)
        for bundle in [incoming, installed, unrelated]: self.assertTrue(bundle.is_dir())
        self.assertNotIn(str(installed), result.stdout)
        self.assertIn('Total size moved: 28 bytes', result.stdout)

    def test_empty_keep_retires_all_unused_copies_and_repeat_is_harmless(self):
        previous = self.bundle('.Checklist-previous-20261020T010000Z-20.app')
        result = self.run_script('--after-install', '--keep', '')
        self.assertEqual(result.returncode, 0, result.stderr);self.assertFalse(previous.exists())
        result = self.run_script('--after-install', '--keep', '')
        self.assertEqual(result.returncode, 0, result.stderr);self.assertIn('Total size moved: 0 bytes', result.stdout)

    def test_running_bundle_is_kept_in_both_modes_until_process_exits(self):
        bundle = self.bundle('.Checklist-previous-20261020T010000Z-20.app')
        executable = bundle / 'Contents/MacOS/sleep';executable.parent.mkdir(parents=True)
        shutil.copyfile('/bin/sleep', executable);executable.chmod(0o755)
        # Give the relocated system executable its own fixture signature.
        subprocess.run(['/usr/bin/codesign', '--force', '--sign', '-', str(executable)], check=True, capture_output=True)
        # Popen waits for exec to finish, so proc_pidpath sees the copied executable.
        process = subprocess.Popen([str(executable), '30'])
        try:
            self.assertIsNone(process.poll())
            for arguments in [('--after-install', '--keep', ''), ('--retire-previous', str(bundle))]:
                result = self.run_script(*arguments)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertTrue(bundle.is_dir());self.assertIn('kept: ' + str(bundle), result.stdout)
                self.assertIn('running process uses this bundle', result.stdout)
                self.assertIn('Total size moved: 0 bytes', result.stdout)
            self.assertEqual(list(self.trash.iterdir()), [])
        finally:
            process.terminate();process.wait(timeout=5)
        result = self.run_script('--retire-previous', str(bundle))
        self.assertEqual(result.returncode, 0, result.stderr);self.assertFalse(bundle.exists())

    def test_process_path_matching_respects_bundle_boundary(self):
        bundle = self.bundle('.Checklist-snapshot.app')
        sibling = Path(str(bundle) + '-other/Contents/MacOS/worker')
        with patch.object(retirement, 'executable_paths', return_value=iter([sibling])), redirect_stdout(io.StringIO()):
            self.assertEqual(retirement.retire([bundle]), 0)
        self.assertFalse(bundle.exists())

    def test_unsearchable_observed_name_neither_stops_scan_nor_hides_bundle_use(self):
        # 7 Dec 2026: lstat EACCES on /private/var/db/analyticsd/events.allowlist stopped all retirement.
        bundle = self.bundle('.Checklist-previous-20261020T010000Z-21.app')
        outside, inside = self.root / 'system-db', bundle / 'Contents/locked'
        for folder in (outside, inside):
            folder.mkdir(parents=True)
            (folder / 'events').write_bytes(b'x')
            folder.chmod(0)
            self.addCleanup(folder.chmod, 0o755)
        with self.assertRaises(PermissionError):  # Python 3.9 Path.is_symlink() raised this; later versions return False.
            os.lstat(outside / 'events')
        paths = retirement.resolved_process_paths([str(outside / 'events'), str(inside / 'events')])
        self.assertEqual(set(paths), {outside / 'events', inside / 'events'})
        self.assertEqual(retirement.used_items(retirement.ProcessSnapshot([outside / 'events']), [bundle]), set())
        self.assertEqual(retirement.used_items(retirement.ProcessSnapshot(paths), [bundle]), {bundle})

    def retire_with_lsof(self, bundle, warnings, status=0, records=''):
        """Retire through the real gate; replace lsof's warnings and exit status, and add records."""
        run = subprocess.run

        def observe(command, **options):
            result = run(command, **options)
            if command[0] == '/usr/sbin/lsof':
                result.stderr, result.returncode = warnings.encode(), status
                result.stdout += records.encode()
            return result

        output = io.StringIO()
        with patch.object(subprocess, 'run', side_effect=observe), redirect_stdout(output), redirect_stderr(output):
            return retirement.retire([bundle]), output.getvalue()

    def test_unrelated_network_mount_warning_lets_an_unused_bundle_move(self):
        for index, warnings in enumerate(['', mount_warning(), mount_warning() + mount_warning('/Volumes/Share', 0x36000018)]):
            with self.subTest(warnings=warnings):
                bundle = self.bundle(f'.Checklist-previous-20261019T01000{index}Z-10.app')
                status, output = self.retire_with_lsof(bundle, warnings)
                self.assertEqual(status, 0, output)
                self.assertFalse(bundle.exists());self.assertIn('moved: ' + str(bundle), output)

    def test_bundle_in_use_is_kept_despite_an_unrelated_mount_warning(self):
        bundle = self.bundle('.Checklist-previous-20261019T010000Z-10.app')
        for use in ('stdin', 'cwd'):
            with self.subTest(use), (bundle / 'payload').open() as payload:
                process = subprocess.Popen(['/bin/sleep', '30'], **{use: payload if use == 'stdin' else bundle})
                payload.close()  # The other process is the only holder.
                try:
                    status, output = self.retire_with_lsof(bundle, mount_warning())
                finally:
                    process.terminate();process.wait(timeout=5)
                self.assertEqual(status, 0, output)
                self.assertIn(f'kept: {bundle} (running process uses this bundle)', output)
                self.assertTrue((bundle / 'payload').is_file());self.assertEqual(list(self.trash.iterdir()), [])
        status, output = self.retire_with_lsof(bundle, mount_warning())
        self.assertEqual(status, 0, output);self.assertFalse(bundle.exists())

    def test_incomplete_inspection_of_the_bundle_keeps_it(self):
        bundle = self.bundle('.Checklist-previous-20261019T010000Z-10.app')
        known, unknown = mount_warning(), 'lsof: WARNING -- child process 4242 may be hung.\n'
        cases = {
            'own device': (mount_warning(device=bundle.lstat().st_dev & 0xffffffff), 0),
            'mount above the bundle': (mount_warning(self.applications), 0),
            'mount above in another case': (mount_warning(str(self.applications).upper()), 0),
            'mount inside the bundle': (mount_warning(bundle / 'mnt'), 0),
            'second mount holds the bundle': (known + mount_warning(self.root), 0),
            'local file system': (mount_warning('/Volumes/Backup', 0x100001e, 'apfs'), 0),
            'escaped mount name': (mount_warning('/Volumes/two\\nlines'), 0),
            'warning without a device': (''.join(known.splitlines(True)[:2]), 0),
            'unknown warning': (unknown, 0),
            'unknown after known': (known + unknown, 0),
            'unknown before known': (unknown + known, 0),
            'failed exit with a known warning': (known, 1),
            'failed exit without text': ('', 1),
        }
        for name, (warnings, exit_status) in cases.items():
            with self.subTest(name):
                status, output = self.retire_with_lsof(bundle, warnings, exit_status)
                self.assertEqual(status, 1, output)
                self.assertIn(f'failed: {bundle} (process inspection incomplete: {warnings.strip()}', output)
                self.assertTrue((bundle / 'payload').is_file());self.assertEqual(list(self.trash.iterdir()), [])

    def test_record_of_an_unread_process_keeps_the_bundle(self):
        """CL-818: lsof 4.91 prints these with exit status 0 and nothing on stderr."""
        bundle = self.bundle('.Checklist-previous-20261019T010000Z-10.app')
        for descriptor, record in [('txt', 'region info error: Operation timed out'),
                                   ('cwd', 'cwd|rtd info error: Operation not permitted'),
                                   ('twd', 'thread info error: Operation not permitted'),
                                   ('err', 'FD info error: Operation not permitted'),
                                   ('err', 'FILEPORT info error: Operation not permitted'),
                                   ('0', 'no more information'), ('0', 'vnode: Input/output error')]:
            for warnings in ('', mount_warning()):
                with self.subTest(record, warnings=bool(warnings)):
                    status, output = self.retire_with_lsof(
                        bundle, warnings, records=f'p4242\0\nf{descriptor}\0n{record}\0\n')
                    self.assertEqual(status, 1, output)
                    self.assertIn(f'failed: {bundle} (process inspection incomplete: {record})', output)
                    self.assertTrue((bundle / 'payload').is_file());self.assertEqual(list(self.trash.iterdir()), [])

    def test_ordinary_records_let_an_unused_bundle_move(self):
        bundle = self.bundle('.Checklist-previous-20261019T010000Z-10.app')
        names = ['vnode: FD unavailable', 'vnode: process unavailable', '(revoked)', 'unknown file type: 12',
                 '/private/tmp/region info error: a file', '->0xa6c6f33b4305dc30']
        status, output = self.retire_with_lsof(bundle, '', records='p4242\0\n' + ''.join(f'f3\0n{n}\0\n' for n in names))
        self.assertEqual(status, 0, output);self.assertFalse(bundle.exists())

    def test_every_root_is_checked_from_a_generator_and_with_a_negative_device(self):
        warnings = mount_warning() + mount_warning(self.applications)
        self.assertFalse(retirement.inspection_complete(warnings, (root for root in [self.applications])))
        self.assertFalse(retirement.inspection_complete(mount_warning(), iter(())))
        with patch.object(Path, 'lstat', return_value=os.stat_result((0, 0, -0x41318cb) + (0,) * 7)):
            for device, complete in ((0xfbece735, False), (0xfbece736, True)):
                self.assertIs(retirement.inspection_complete(mount_warning(device=device), [self.applications]), complete)

    def test_mount_warning_still_refuses_a_caller_that_names_no_roots(self):
        observed = subprocess.CompletedProcess([], 0, stdout=b'', stderr=mount_warning().encode())
        with patch.object(subprocess, 'run', return_value=observed), \
             patch.object(subprocess, 'check_output', return_value=b''):
            self.assertEqual(retirement.running_paths(roots=[self.applications]), [])
            with self.assertRaisesRegex(ValueError, 'process inspection incomplete'):
                retirement.running_paths()

    def test_retire_previous_explicit_path(self):
        bundle = self.bundle('.Checklist-previous-20261020T010000Z-20.app')
        result = self.run_script('--retire-previous', str(bundle))
        self.assertEqual(result.returncode, 0, result.stderr);self.assertFalse(bundle.exists())
        self.assertIn('moved: ' + str(bundle), result.stdout)
        result = self.run_script('--retire-previous', str(bundle))
        self.assertEqual(result.returncode, 0, result.stderr);self.assertIn('bundle is already absent', result.stdout)

    def test_retire_previous_uses_newest_receipt_under_build_root(self):
        old = self.bundle('.Checklist-previous-20261019T010000Z-10.app')
        newest = self.bundle('.Checklist-previous-20261020T010000Z-20.app')
        old_record = self.root / '.local/build/last-install.json';old_record.parent.mkdir(parents=True)
        new_record = self.root / '.local/build/capture/last-install.json';new_record.parent.mkdir()
        old_record.write_text(json.dumps({'previous_bundle': str(old)}))
        new_record.write_text(json.dumps({'previous_bundle': str(newest)}))
        os.utime(old_record, ns=(1_000_000_000, 1_000_000_000))
        os.utime(new_record, ns=(2_000_000_000, 2_000_000_000))
        with patch.object(retirement, 'REPO', self.root), \
             patch.object(sys, 'argv', [str(SCRIPT), '--applications-root', str(self.applications), '--retire-previous']), \
             redirect_stdout(io.StringIO()) as output:
            self.assertEqual(retirement.main(), 0)
        self.assertTrue(old.exists());self.assertFalse(newest.exists())
        self.assertIn('moved: ' + str(newest), output.getvalue())

    def test_rollback_retirement_holds_lock_while_removing_selected_bundle(self):
        bundle = self.bundle('.Checklist-previous-20261020T010000Z-20.app')
        argv = [str(SCRIPT), '--applications-root', str(self.applications), '--retire-previous', str(bundle)]
        trash_bundle = retirement.trash

        def checked_trash(path):
            with self.assertRaisesRegex(publication.PublicationBusy, 'rollback bundle retirement'):
                with publication.publication_lock('fixture contender', timeout=0):
                    self.fail('rollback bundle retirement did not hold the publication lock')
            return trash_bundle(path)

        with patch.object(sys, 'argv', argv), patch.object(retirement, 'executable_paths', return_value=()), \
             patch.object(retirement, 'trash', side_effect=checked_trash), redirect_stdout(io.StringIO()):
            self.assertEqual(retirement.main(), 0)
        with publication.publication_lock('fixture after retirement', timeout=0):
            self.assertFalse(bundle.exists())

    def test_receipt_without_previous_bundle_is_a_noop(self):
        record = self.root / '.local/build/last-install.json';record.parent.mkdir(parents=True)
        record.write_text(json.dumps({'previous_bundle': None}))
        with patch.object(retirement, 'REPO', self.root), \
             patch.object(sys, 'argv', [str(SCRIPT), '--applications-root', str(self.applications), '--retire-previous']), \
             redirect_stdout(io.StringIO()) as output:
            self.assertEqual(retirement.main(), 0)
        self.assertIn('no previous bundle recorded', output.getvalue());self.assertEqual(list(self.trash.iterdir()), [])

    def test_refuses_non_previous_and_outside_paths(self):
        installed = self.bundle('Checklist.app')
        snapshot = self.bundle('.Checklist-snapshot-old.app')
        outside = self.root / '.Checklist-previous-20261020T010000Z-20.app';outside.mkdir()
        for path in [installed, snapshot, outside]:
            with self.subTest(path=path):
                result = self.run_script('--retire-previous', str(path))
                self.assertNotEqual(result.returncode, 0);self.assertTrue(path.is_dir())
                self.assertIn('applications folder', result.stderr)
        self.assertEqual(list(self.trash.iterdir()), [])

    def test_failed_move_keeps_source_and_exits_nonzero(self):
        bundle = self.bundle('.Checklist-snapshot-old.app')
        blocked = self.root / 'not-a-folder';blocked.write_text('blocked')
        self.environment['CHECKLIST_TRASH_DIR'] = str(blocked)
        result = self.run_script('--after-install', '--keep', '')
        self.assertNotEqual(result.returncode, 0);self.assertTrue(bundle.is_dir())
        self.assertIn('failed: ' + str(bundle), result.stderr)
        self.assertIn('Total size moved: 0 bytes', result.stdout)
        self.assertEqual(list(self.trash.iterdir()), [])

    def test_native_trash_routes_report_destination_without_finder(self):
        bundle = self.bundle('.Checklist-snapshot-old\nfixture.app')
        destination = self.trash / bundle.name
        metadata = bundle.lstat()
        stdout = (json.dumps({'path': str(bundle), 'destination': str(destination)}) + '\n').encode()
        result = subprocess.CompletedProcess([], 0, stdout=stdout, stderr=b'')
        for identity in (None, (metadata.st_dev, metadata.st_ino), ()):
            with self.subTest(identity_checked=identity is not None), \
                 patch.object(retirement.subprocess, 'run', return_value=result) as runner:
                self.assertEqual(retirement.native_trash(bundle, identity=identity), destination)
                runner.assert_called_once()
                command, = runner.call_args.args
                self.assertEqual(command[:4], ['/usr/bin/osascript', '-l', 'JavaScript', '-e'])
                self.assertIn('trashItemAtURLResultingItemURLError', command[4])
                self.assertNotIn('finder', command[4].casefold())
                self.assertEqual(command[-1], str(bundle))
                if identity is None:
                    self.assertEqual(command[5:-1], [])
                else:
                    guard, = command[5:-1]
                    self.assertTrue(guard.startswith(retirement.TRASH_IDENTITY_PREFIX))
                    self.assertEqual(json.loads(guard.removeprefix(retirement.TRASH_IDENTITY_PREFIX)),
                                     [[str(device_or_inode) for device_or_inode in identity]])
                self.assertEqual(runner.call_args.kwargs, {'capture_output': True, 'timeout': 45})
        self.assertTrue(bundle.is_dir())
        self.assertEqual(list(self.trash.iterdir()), [])

    def test_source_has_no_permanent_delete_calls_and_is_executable(self):
        tree = ast.parse(SCRIPT.read_text())
        calls = [node.func.attr if isinstance(node.func, ast.Attribute) else node.func.id
                 for node in ast.walk(tree) if isinstance(node, ast.Call) and isinstance(node.func, (ast.Attribute, ast.Name))]
        for forbidden in ['unlink', 'rmtree', 'remove', 'rmdir', 'removedirs', 'system', 'popen']:
            self.assertNotIn(forbidden, calls)
        for node in ast.walk(tree):
            if isinstance(node, ast.Constant) and isinstance(node.value, str):
                self.assertNotIn('rm -', node.value)
                self.assertNotIn('removeItemAt', node.value)
        self.assertEqual(SCRIPT.stat().st_mode & 0o777, 0o755)

    def test_help_names_required_installed_checks(self):
        result = self.run_script('--help')
        self.assertEqual(result.returncode, 0);self.assertIn('only after the installed checks pass', ' '.join(result.stdout.split()))

    def test_installer_hook_runs_after_verification_and_failure_only_warns(self):
        # Execute the bounded tail with stubbed Python, never the installer itself.
        script = (REPO / 'script/build_and_run.sh').read_text()
        start = script.index('# Installed verification is mandatory')
        recovery = script[start:script.index('phase stop install', start)]
        hooks = script[script.index('echo "Installed $DEST"'):script.index('# Interactive modes can wait')]
        hook = script.index('python3 "$ROOT_DIR/script/retire_old_bundles.py" --after-install')
        self.assertLess(hook, script.index('lldb --'))
        self.assertLess(hook, script.index('/usr/bin/log stream'))
        binary = self.root / 'bin';binary.mkdir();trace = self.root / 'trace.jsonl'
        stub = binary / 'python3'
        stub.write_text('#!' + sys.executable + '\n' + """import json,os,sys
with open(os.environ['TRACE'], 'a') as output: output.write(json.dumps(sys.argv[1:]) + '\\n')
if sys.argv[1].endswith('install_recovery.py'):
    exit_code = os.environ['VERIFY_EXIT']
elif sys.argv[1].endswith('install_skill.py'):
    exit_code = '0'
elif sys.argv[1].endswith('retire_old_bundles.py'):
    exit_code = os.environ['RETIRE_EXIT']
elif sys.argv[1] == '-':
    source = sys.stdin.read()
    if 'from clean_builds import post_install' not in source:
        raise SystemExit('Unexpected cleanup heredoc')
    exit_code = os.environ['CLEANUP_EXIT']
else:
    raise SystemExit('Unexpected Python call')
if sys.argv[1] == '-': print('fixture cleanup exit '+exit_code, flush=True)
raise SystemExit(int(exit_code))
""")
        stub.chmod(0o755)
        previous = self.bundle('.Checklist-previous-20261020T010000Z-20.app')
        cases = [(0, 0, 0, '1'), (0, 1, 0, '0'), (0, 0, 1, '1'), (0, 1, 1, '1'), (1, 0, 0, '1')]
        for index, (verify, retire, cleanup, had_previous) in enumerate(cases):
            with self.subTest(verify=verify, retire=retire, cleanup=cleanup, previous=had_previous):
                trace.write_text('')
                capture = self.root / f'capture with spaces {index}';capture.mkdir()
                build = self.root / f'build-{index}';(build/'.build-lock').mkdir(parents=True)
                environment = dict(self.environment, MODE='--install-stage', ROOT_DIR=str(REPO), DEST=str(self.applications / 'Checklist.app'),
                                   BUILD_ROOT=str(build), BUILD_LOCK_OWNED='1', CAPTURE_DIR=str(capture), HAD_PREVIOUS=had_previous, PREVIOUS=str(previous), INSTALL_STARTED='1234', TRACE=str(trace),
                                   INCOMING=str(self.applications / '.incoming.app'), REJECTED=str(self.applications / '.rejected.app'),
                                   UPGRADE_PREPARATION='{"needs_upgrade":false}',
                                   VERIFY_EXIT=str(verify), RETIRE_EXIT=str(retire), CLEANUP_EXIT=str(cleanup),
                                   PUBLICATION_FD='9',
                                   PATH=str(binary) + os.pathsep + os.environ['PATH'])
                setup = ('set -euo pipefail\nrmdir() { mv "$1" "$BUILD_ROOT/released-lock"; }\n'
                         'publication_release() { :; }\n')
                result = subprocess.run(['bash', '-c', setup + recovery + hooks + '\nwait'],
                                        env=environment, capture_output=True, text=True, timeout=15)
                calls = [json.loads(line) for line in trace.read_text().splitlines()]
                self.assertEqual(calls[0], [str(REPO / 'script/install_recovery.py'), str(REPO),
                                           environment['DEST'], environment['INCOMING'], str(previous),
                                           environment['REJECTED'], environment['UPGRADE_PREPARATION'], '1234'])
                if verify:
                    self.assertEqual(result.returncode, 1)
                    self.assertEqual(len(calls), 1)
                    self.assertNotIn('Warning:', result.stderr)
                    self.assertNotIn('After the installed checks pass', result.stdout)
                else:
                    self.assertEqual(result.returncode, 0, result.stderr)
                    cleanup_log = (capture / 'post-install-cleanup.jsonl').read_text()
                    self.assertIn('fixture cleanup exit '+str(cleanup), cleanup_log)
                    started = json.loads(cleanup_log.splitlines()[0])
                    self.assertEqual(started['action'], 'post_install_cleanup_started')
                    self.assertTrue(started['attempt'])
                    self.assertFalse((build/'.build-lock').exists())
                    self.assertEqual(calls[1:-2], [
                        [str(REPO / 'script/install_skill.py'), '--apply', '--source',
                         str(Path(environment['DEST']) / 'Contents/Resources/skills/checklist')],
                        [str(SCRIPT), '--after-install', '--keep', str(previous) if had_previous == '1' else ''],
                    ])
                    # CL-372: the release is in the foreground and the build cleanup in the background, in either order.
                    self.assertCountEqual(calls[-2:], [
                        ['-', str(REPO), str(capture), started['attempt']],
                        ['-', str(REPO)],
                    ])
                    self.assertIn('Build cleanup started in background', result.stdout)
                    self.assertEqual('Warning: old Checklist bundles' in result.stderr, bool(retire))
                    self.assertNotIn('Warning: build cleanup', result.stderr)
                    self.assertIn('--retire-previous', result.stdout)
                    if had_previous == '1': self.assertIn('Previous bundle retained at ' + str(previous), result.stdout)
                self.assertTrue(previous.is_dir());self.assertEqual(list(self.trash.iterdir()), [])


if __name__ == '__main__':
    unittest.main()
