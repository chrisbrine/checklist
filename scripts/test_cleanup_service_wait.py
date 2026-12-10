#!/usr/bin/env python3
"""Post-install readiness tests: temporary markers, fake readers and fake time."""

import contextlib
import io
import json
from pathlib import Path
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'script'))
import clean_builds
import clean_scratch
from cleanup_service_wait import CLICallError, ServiceReadiness, StatusRefusal, cli_payload, is_refusal


class CleanupCLIReplyTests(unittest.TestCase):
    def test_container_cli_resolves_the_project_from_its_working_directory(self):
        def run(command, **kwargs):
            self.assertEqual(kwargs['cwd'], ROOT)
            self.assertEqual(json.loads(command[3]), {})
            return subprocess.CompletedProcess(command, 0, '{"projects":[{"id":"test-project"}]}', '')

        with patch('subprocess.run', side_effect=run):
            project = clean_builds.resolve_project(ROOT, Path('/shared/bin/checklist'), None)
        self.assertEqual(project, 'test-project')

    def test_build_and_scratch_status_readers_accept_both_cli_reply_shapes(self):
        repo = ROOT
        row = {'id': 'test-ticket', 'key': 'CL-1', 'status_category': 'active'}
        for wrapped in [False, True]:
            with self.subTest(wrapped=wrapped):
                def run(command, **_kwargs):
                    method = command[2]
                    args = json.loads(command[3])
                    self.assertEqual(args, {
                        'task_get': {'project_id': 'test-project', 'key': 'CL-1'},
                        'task_list': {'project_id': 'test-project', 'keys': ['CL-1'],
                                      'fields': ['status_category'], 'limit': 100},
                    }[method])
                    data = row if method == 'task_get' else {'tasks': [row], 'has_more': False}
                    reply = {'data': data} if wrapped else data
                    return subprocess.CompletedProcess(command, 0, json.dumps(reply), '')

                with patch('subprocess.run', side_effect=run):
                    builds = clean_builds.status_reader(repo, Path('/fixture-cli'), 'test-project')
                    scratch = clean_scratch.cli_status_reader(Path('/fixture-cli'), repo, 'test-project')
                    self.assertEqual(builds({'CL-1'}), {'CL-1': 'active'})
                    self.assertEqual(scratch({'CL-1'}), {'CL-1': 'active'})

    def test_cli_reply_rejects_errors_and_missing_envelope_data(self):
        replies = [
            ({'error': {'code': 'NO_SESSION_ID'}, 'data': {'tasks': []}}, 'NO_SESSION_ID'),
            ({'error': 'unknown', 'data': {'tasks': []}}, 'INVALID_RESPONSE'),
            ({'command_outcome': 'succeeded'}, 'INVALID_RESPONSE'),
            ({'data': []}, 'INVALID_RESPONSE'),
        ]
        for reply, code in replies:
            with self.subTest(reply=reply), self.assertRaises(StatusRefusal) as refused:
                cli_payload(json.dumps(reply))
            self.assertEqual(refused.exception.code, code)

    def test_nonzero_cli_exit_preserves_server_and_broker_refusal_codes(self):
        failures = [
            (json.dumps({'error': {'code': 'NOT_FOUND'}}), '', 'NOT_FOUND'),
            ('', 'Checklist: Checklist container host refused this read-only CLI channel: NO_SESSION_ID',
             'NO_SESSION_ID'),
        ]
        for stdout, stderr, code in failures:
            with self.subTest(code=code):
                error = subprocess.CalledProcessError(1, ['checklist'], stdout, stderr)
                reader = clean_builds.status_reader(ROOT, Path('/fixture-cli'), 'test-project')
                with patch('subprocess.run', side_effect=error), self.assertRaises(CLICallError) as refused:
                    reader({'CL-1'})
                self.assertEqual(refused.exception.code, code)
                self.assertTrue(is_refusal(refused.exception))


class FakeClock:
    def __init__(self):
        self.seconds = 0.0
        self.sleeps = []

    def now(self):
        return self.seconds

    def sleep(self, seconds):
        self.sleeps.append(seconds)
        self.seconds += seconds


class ServiceReadinessTests(unittest.TestCase):
    def setUp(self):
        self.clock = FakeClock()
        self.reports = []
        self.wait = ServiceReadiness(clock=self.clock.now, sleep=self.clock.sleep,
                                     report=self.reports.append)

    def test_reader_fails_twice_then_succeeds_with_measured_wait(self):
        calls = []

        def reader(keys):
            calls.append(keys)
            if len(calls) <= 2:
                raise ConnectionError('new service is still starting')
            return {'CL-372': 'done'}

        self.assertEqual(self.wait.read(reader, ['CL-372']), {'CL-372': 'done'})
        self.assertEqual(len(calls), 3)
        self.assertEqual(self.clock.sleeps, [1.0, 1.0])
        self.assertEqual(self.reports, [{'action': 'release_done_service_wait',
            'status': 'ready', 'waited_seconds': 2.0, 'attempts': 3}])

    def test_deadline_includes_cli_time_and_is_shared_by_every_subprocess(self):
        budgets = []

        def reader(keys):
            for _ in range(8):
                budgets.append(self.wait.call_timeout())
                # A stuck CLI is terminated within the supplied subprocess timeout.
                self.clock.seconds += budgets[-1]
                if self.clock.seconds >= 60:
                    raise subprocess.TimeoutExpired('fake CLI', budgets[-1])
            return {'CL-372': 'done'}

        with self.assertRaises(TimeoutError):
            self.wait.read(reader, ['CL-372'])
        self.assertEqual(self.clock.seconds, 60)
        self.assertEqual(budgets, [10.0] * 6)
        self.assertEqual(self.clock.sleeps, [])
        self.assertEqual(self.reports[-1]['waited_seconds'], 60.0)
        self.assertEqual(self.reports[-1]['status'], 'unavailable')

    def test_remaining_budget_shrinks_and_sleep_does_not_cross_deadline(self):
        self.wait = ServiceReadiness(timeout_seconds=2.5, retry_interval_seconds=2,
            clock=self.clock.now, sleep=self.clock.sleep, report=self.reports.append)
        budgets = []

        def reader(keys):
            budgets.append(self.wait.call_timeout())
            raise ConnectionError('unavailable')

        with self.assertRaises(TimeoutError):
            self.wait.read(reader, ['CL-372'])
        self.assertEqual(budgets, [2.5, 0.5])
        self.assertEqual(self.clock.sleeps, [2, 0.5])
        self.assertEqual(self.clock.seconds, 2.5)
        self.assertEqual(self.reports[-1]['attempts'], 2)

    def test_actual_cli_reader_shares_deadline_across_project_and_ticket_calls(self):
        calls = []

        def run(arguments, **kwargs):
            calls.append((arguments[2], kwargs['timeout']))
            self.clock.seconds += kwargs['timeout']
            if self.clock.seconds >= 60:
                raise subprocess.TimeoutExpired(arguments, kwargs['timeout'])
            if arguments[2] == 'project_resolve':
                data = {'projects': [{'id': 'fixture-project'}]}
            else:
                key = json.loads(arguments[3])['key']
                data = {'key': key, 'status_category': 'done'}
            return SimpleNamespace(stdout=json.dumps({'data': data}))

        reader = clean_scratch.cli_status_reader(Path('/fake/checklist'), ROOT,
                                                  timeout=self.wait.call_timeout)
        with patch.object(clean_scratch.subprocess, 'run', side_effect=run):
            with self.assertRaises(TimeoutError):
                self.wait.read(reader, ['CL-' + str(i) for i in range(10)])
        self.assertEqual(calls, [('project_resolve', 10.0)] + [('task_get', 10.0)] * 5)
        self.assertEqual(self.clock.seconds, 60)
        self.assertEqual(self.clock.sleeps, [])

    def test_after_timeout_later_folders_do_not_restart_wait_or_reader(self):
        calls = []

        def reader(keys):
            calls.append(keys)
            raise ValueError('new service unavailable')

        with self.assertRaises(TimeoutError):
            self.wait.read(reader, ['CL-372'])
        count = len(calls)
        with self.assertRaises(TimeoutError):
            self.wait.read(reader, ['CL-367'])
        self.assertEqual(len(calls), count)
        self.assertEqual(self.clock.seconds, 60)
        self.assertEqual(len(self.reports), 1)

    def test_after_readiness_status_error_is_not_retried(self):
        self.wait.read(lambda keys: {'CL-372': 'done'}, ['CL-372'])

        def failed(keys):
            raise ValueError('malformed later status')

        with self.assertRaisesRegex(ValueError, 'malformed later status'):
            self.wait.read(failed, ['CL-367'])
        self.assertEqual(self.clock.sleeps, [])
        self.assertEqual(len(self.reports), 1)
        self.assertEqual(self.wait.call_timeout(), 60)


class CLICallErrorTests(unittest.TestCase):
    def test_stderr_gives_code_and_text_and_never_the_arguments(self):
        error = CLICallError(1, ['checklist', 'call', 'task_get'], '', 'Checklist: METHOD_UNAVAILABLE: no such tool\n')
        self.assertEqual((error.code, str(error)), ('METHOD_UNAVAILABLE', 'METHOD_UNAVAILABLE: no such tool'))
        self.assertTrue(is_refusal(error))

    def test_secrets_are_removed_and_the_text_is_bounded(self):
        token = 'a1B2' * 16
        error = CLICallError(1, ['checklist'], '', f'Checklist: BAD: credential={token} token: shortvalue {"x " * 400}\n')
        self.assertNotIn(token, str(error))
        self.assertNotIn('shortvalue', str(error))
        self.assertLessEqual(len(error.text), 300)

    def test_unready_and_uncoded_failures_stay_retryable(self):
        for stderr in ('Checklist: SERVICE_UNAVAILABLE: x\n', 'Checklist: STORAGE_UPGRADING: x\n', '', 'Killed\n', None):
            with self.subTest(stderr=stderr):
                self.assertFalse(is_refusal(CLICallError(1, ['checklist'], '', stderr)))
        self.assertFalse(is_refusal(ValueError('bad reply')))
        self.assertFalse(is_refusal(subprocess.TimeoutExpired(['checklist'], 10)))
        self.assertEqual(str(CLICallError(70, ['checklist'], '', 'Killed\n')), 'CLI exit status 70: Killed')


class PostInstallServiceReadinessTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(dir='/private/tmp')
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.sessions = self.root / 'sessions'
        self.scratch = self.sessions / 'Checklist-fixture' / 'installer' / 'scratchpad'
        self.scratch.mkdir(parents=True)
        self.qualification = self.root / 'qualification'
        self.qualification.mkdir()
        self.clock = FakeClock()
        self.wait = ServiceReadiness(clock=self.clock.now, sleep=self.clock.sleep)

    def marked(self, name, key):
        path = self.scratch / name
        path.mkdir()
        clean_scratch.write_marker(path, 'installer', 'CL-372 temporary fixture', tickets=[key])
        return path

    def release(self, reader=None, environ=None):
        output = io.StringIO()
        with contextlib.redirect_stdout(output), patch.object(clean_builds, 'ServiceReadiness', return_value=self.wait):
            result = clean_builds.release_done(self.root, environ=environ or {'CODEX_THREAD_ID': 'installer'},
                reader=reader, sessions_root=self.sessions, qualification_root=self.qualification)
        return result, [json.loads(line) for line in output.getvalue().splitlines()]

    def test_healthy_service_probe_precedes_scoped_reads_in_registered_workspace(self):
        marker = self.marked('finished', 'CL-372')
        checkout = self.root / 'registered'
        checkout.mkdir()
        calls = []

        def run(arguments, **kwargs):
            calls.append(tuple(arguments[1:3]))
            if arguments[1] == 'service':
                self.assertNotIn('cwd', kwargs)
            else:
                self.assertEqual(kwargs['cwd'], checkout)
            if len(calls) == 1:
                raise subprocess.CalledProcessError(1, arguments, stderr='Checklist: SERVICE_UNAVAILABLE: starting')
            if arguments[1] == 'service':
                self.assertEqual(kwargs['timeout'], 10.0)
                data = {'name': 'Checklist', 'version': '1', 'capabilities': ['durable_store']}
            elif arguments[2] == 'project_resolve':
                self.assertEqual(json.loads(arguments[3]), {'workspace_path': str(checkout)})
                data = {'projects': [{'id': 'fixture-project'}]}
            else:
                self.assertEqual(json.loads(arguments[3]), {'project_id': 'fixture-project', 'key': 'CL-372'})
                data = {'key': 'CL-372', 'status_category': 'done'}
            return SimpleNamespace(stdout=json.dumps({'data': data}))

        with patch.object(clean_builds.subprocess, 'run', side_effect=run):
            result, events = self.release(environ={'CODEX_THREAD_ID': 'installer', 'CHECKLIST_WORKSPACE': str(checkout)})
        self.assertEqual(result, 0)
        self.assertEqual(calls, [('service', 'status'), ('service', 'status'),
                                 ('call', 'project_resolve'), ('call', 'task_get')])
        self.assertEqual(self.clock.sleeps, [1.0])
        self.assertEqual(events[0]['status'], 'ready')
        self.assertTrue(clean_scratch.ticket_released(marker))

    def test_scoped_refusal_after_healthy_probe_is_reported_once_and_preserves_markers(self):
        markers = [self.marked('first', 'CL-372'), self.marked('second', 'CL-367')]
        calls = []

        def run(arguments, **kwargs):
            calls.append(tuple(arguments[1:3]))
            if arguments[1] == 'service':
                return SimpleNamespace(stdout=json.dumps({
                    'data': {'name': 'Checklist', 'version': '1', 'capabilities': ['durable_store']},
                }))
            self.assertEqual(arguments[2], 'project_resolve')
            raise subprocess.CalledProcessError(1, arguments, stderr='Checklist: NATIVE_SESSION_MISMATCH: wrong workspace')

        errors = io.StringIO()
        with patch.object(clean_builds.subprocess, 'run', side_effect=run), contextlib.redirect_stderr(errors):
            result, events = self.release()
        self.assertEqual(result, 1)
        self.assertEqual(calls, [('service', 'status'), ('call', 'project_resolve')])
        self.assertEqual(self.clock.sleeps, [])
        self.assertEqual(events[0]['status'], 'ready')
        self.assertEqual(events[-1]['code'], 'NATIVE_SESSION_MISMATCH')
        self.assertIn('NATIVE_SESSION_MISMATCH: wrong workspace', errors.getvalue())
        self.assertTrue(all(not clean_scratch.ticket_released(path) for path in markers))

    def test_post_install_releases_after_reader_fails_twice(self):
        done = self.marked('finished', 'CL-372')
        active = self.marked('unfinished', 'CL-367')
        calls = []

        def reader(keys):
            calls.append(keys)
            # No marker may be released before a complete successful read.
            if len(calls) <= 2:
                self.assertFalse(clean_scratch.read_marker(done)['released'])
                self.assertFalse(clean_scratch.read_marker(active)['released'])
                raise ConnectionError('starting')
            return {key: ('done' if key == 'CL-372' else 'active') for key in keys}

        result, events = self.release(reader)
        self.assertEqual(result, 0)
        self.assertTrue(clean_scratch.read_marker(done)['released'])
        self.assertFalse(clean_scratch.read_marker(active)['released'])
        self.assertEqual(self.clock.seconds, 2)
        wait = next(event for event in events if event['action'] == 'release_done_service_wait')
        self.assertEqual((wait['status'], wait['waited_seconds'], wait['attempts']), ('ready', 2.0, 3))

    def fake_cli(self, *answers):
        """A real executable: each call takes the next (exit, stderr) answer; the last repeats."""
        state = self.root / 'calls'
        script = self.root / 'checklist'
        script.write_text('#!/usr/bin/env python3\n'
                          'import json, pathlib, sys\n'
                          f'state = pathlib.Path({str(state)!r})\n'
                          'n = int(state.read_text()) if state.exists() else 0\n'
                          'state.write_text(str(n + 1))\n'
                          f'answers = {answers!r}\n'
                          'code, text = answers[min(n, len(answers) - 1)]\n'
                          'if code:\n'
                          '    sys.stderr.write(text)\n'
                          '    sys.exit(code)\n'
                          'method, arguments = sys.argv[2], json.loads(sys.argv[3])\n'
                          "data = {'projects': [{'id': 'p'}]} if method == 'project_resolve' else "
                          "{'key': arguments['key'], 'status_category': 'done'}\n"
                          "print(json.dumps({'data': data}))\n")
        script.chmod(0o755)
        return clean_scratch.cli_status_reader(script, self.root, timeout=self.wait.call_timeout), state

    def test_cli_reader_that_is_unready_twice_then_answers_still_releases(self):
        done = self.marked('finished', 'CL-372')
        reader, state = self.fake_cli((1, 'Checklist: SERVICE_UNAVAILABLE: XPC service unavailable.\n'),
                                      (1, 'Checklist: SERVICE_UNAVAILABLE: XPC service unavailable.\n'), (0, ''))
        result, events = self.release(reader)
        self.assertEqual(result, 0)
        self.assertTrue(clean_scratch.read_marker(done)['released'])
        self.assertEqual(self.clock.sleeps, [1.0, 1.0])
        wait = next(event for event in events if event['action'] == 'release_done_service_wait')
        self.assertEqual((wait['status'], wait['attempts']), ('ready', 3))

    def test_definite_refusal_stops_without_retries_and_names_the_code(self):
        for code, text in (('NATIVE_SESSION_MISMATCH', "Claude's current session registry does not match this native process and workspace."),
                           ('SETUP_REQUIRED', "Use Checklist from a Codex or Claude thread in this project's workspace to connect automatically.")):
            with self.subTest(code=code):
                self.setUp()
                paths = [self.marked('one', 'CL-372'), self.marked('two', 'CL-367')]
                before = {path: (path / clean_scratch.WORKSPACE_MARKER).read_bytes() for path in paths}
                reader, state = self.fake_cli((1, f'Checklist: {code}: {text}\n'))
                errors = io.StringIO()
                with contextlib.redirect_stderr(errors):
                    result, events = self.release(reader)
                self.assertEqual(result, 1)
                self.assertEqual(state.read_text(), '1')  # one CLI call in all, also for the second folder
                self.assertEqual((self.clock.sleeps, self.clock.seconds), ([], 0))
                wait = next(event for event in events if event['action'] == 'release_done_service_wait')
                self.assertEqual((wait['status'], wait['attempts'], wait['code']), ('refused', 1, code))
                self.assertEqual(wait['reason'], f'{code}: {text}')
                final = [event for event in events if event['action'] == 'release_done'][-1]
                self.assertEqual((final['status'], final['code'], final['attempts']), ('failed', code, 1))
                self.assertIn(code, errors.getvalue())
                self.assertEqual({path: (path / clean_scratch.WORKSPACE_MARKER).read_bytes() for path in paths}, before)

    def test_timeout_event_names_the_last_cli_code(self):
        self.marked('finished', 'CL-372')
        reader, state = self.fake_cli((1, 'Checklist: SERVICE_UNAVAILABLE: The registered Mach service did not respond.\n'))
        with contextlib.redirect_stderr(io.StringIO()):
            result, events = self.release(reader)
        self.assertEqual(result, 1)
        wait = next(event for event in events if event['action'] == 'release_done_service_wait')
        self.assertEqual((wait['status'], wait['code']), ('unavailable', 'SERVICE_UNAVAILABLE'))
        self.assertIn('SERVICE_UNAVAILABLE: The registered Mach service', wait['reason'])
        final = [event for event in events if event['action'] == 'release_done'][-1]
        self.assertEqual(final['code'], 'SERVICE_UNAVAILABLE')

    def test_ambiguous_project_is_a_refusal(self):
        self.marked('finished', 'CL-372')
        script = self.root / 'checklist'
        script.write_text("#!/bin/sh\necho '{\"data\":{\"projects\":[]}}'\n")
        script.chmod(0o755)
        reader = clean_scratch.cli_status_reader(script, self.root, timeout=self.wait.call_timeout)
        with contextlib.redirect_stderr(io.StringIO()):
            result, events = self.release(reader)
        self.assertEqual(result, 1)
        self.assertEqual(self.clock.sleeps, [])
        wait = next(event for event in events if event['action'] == 'release_done_service_wait')
        self.assertEqual((wait['status'], wait['code']), ('refused', 'PROJECT_SCOPE_AMBIGUOUS'))

    def test_all_status_reads_share_the_total_limit(self):
        self.marked('one', 'CL-372')
        self.marked('two', 'CL-367')
        self.marked('three', 'CL-368')
        calls = []

        def reader(keys):
            calls.append(keys)
            self.clock.seconds += 50
            return {key: 'active' for key in keys}

        with contextlib.redirect_stderr(io.StringIO()):
            result, events = self.release(reader)
        self.assertEqual((result, len(calls)), (1, 2))  # 100 s used at the third folder: no third read
        self.assertEqual(self.wait.total_seconds, 90)
        self.assertIn('read_budget_exhausted', {event.get('status') for event in events})
        self.assertEqual(self.wait.failure.args[0], 'status reads did not finish within 90 seconds')

    def test_post_install_timeout_preserves_all_marker_bytes_and_reports_failure(self):
        paths = [self.marked('one', 'CL-372'), self.marked('two', 'CL-367')]
        before = {path: (path / clean_scratch.WORKSPACE_MARKER).read_bytes() for path in paths}

        def reader(keys):
            raise ConnectionError('service never ready')

        result, events = self.release(reader)
        self.assertEqual(result, 1)
        self.assertEqual(before, {path: (path / clean_scratch.WORKSPACE_MARKER).read_bytes() for path in paths})
        self.assertEqual(self.clock.seconds, 60)
        waits = [event for event in events if event['action'] == 'release_done_service_wait']
        self.assertEqual(len(waits), 1)
        self.assertEqual((waits[0]['status'], waits[0]['waited_seconds']), ('unavailable', 60.0))
        self.assertEqual(len([event for event in events if event['action'] == 'kept_error']), 2)


if __name__ == '__main__':
    unittest.main()
