#!/usr/bin/env python3
"""Bounded read-only service readiness at the post-install release boundary."""

import json
from pathlib import Path
import re
import subprocess
import sys
import time


READ_ERRORS = (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError)

# CLI error codes that mean the service is not ready yet (CL-372). Every other code
# is a definite answer: another attempt gets the same one, so it stops the wait.
UNREADY_CODES = frozenset({
    'SERVICE_UNAVAILABLE', 'SERVICE_NOT_READY', 'NOT_READY', 'STORAGE_UPGRADING', 'STORAGE_DRAINING',
    'STORAGE_NOT_READY', 'STORE_BUSY', 'OUTCOME_UNKNOWN', 'INVALID_RESPONSE', 'COMMAND_FAILED'})
# Service wait plus the status reads after it: the installer waits for this in the foreground.
TOTAL_READ_SECONDS = 90.0
_REFUSAL_CODE = r'[A-Z][A-Z0-9_]{2,}'
_ERROR_LINE = re.compile(rf'^(?:Checklist:\s*)?({_REFUSAL_CODE}):\s*(.*)$')
_CHANNEL_REFUSAL = re.compile(rf'^Checklist: Checklist container host refused this read-only CLI channel: ({_REFUSAL_CODE})$')
_NAMED_SECRET = re.compile(r'(?i)\b(token|secret|password|credential|api[_-]?key)\b(\s*[=:]\s*)\S+')
_LONG_SECRET = re.compile(r'[A-Za-z0-9_-]{40,}')
_CONTAINER_CLI = Path('/shared/bin/checklist')


def public_text(text, limit=300):
    """One bounded log line: never a token, a credential or a whole stderr."""
    return _LONG_SECRET.sub('[redacted]', _NAMED_SECRET.sub(r'\1\2[redacted]', text))[:limit]


def structured_refusal(error):
    code = error.get('code') if isinstance(error, dict) else None
    if isinstance(code, str) and re.fullmatch(_REFUSAL_CODE, code):
        return code, public_text(str(error.get('message', 'Checklist refused')).split('\n', 1)[0])
    return None


def cli_error_details(output, stderr):
    try:
        reply = json.loads(output or '{}')
    except (ValueError, TypeError):
        reply = None
    refusal = structured_refusal(reply.get('error')) if isinstance(reply, dict) else None
    if refusal:
        return refusal
    lines = [line.strip() for line in (stderr or '').splitlines() if line.strip()]
    for line in lines:
        standard = _ERROR_LINE.fullmatch(line)
        if standard:
            return standard.group(1), public_text(standard.group(2))
        channel = _CHANNEL_REFUSAL.fullmatch(line)
        if channel:
            return channel.group(1), 'Checklist container host refused the read-only CLI channel'
    return None, public_text(lines[0] if lines else '')


class CLICallError(subprocess.CalledProcessError):
    """A failed CLI call that keeps the CLI's own refusal code and text. The text
    of a plain CalledProcessError names only the command and its exit status."""

    def __init__(self, returncode, cmd, output=None, stderr=None):
        super().__init__(returncode, cmd, output=output, stderr=stderr)
        self.code, self.text = cli_error_details(output, stderr)

    def __str__(self):
        return f'{self.code}: {self.text}' if self.code else f'CLI exit status {self.returncode}: {self.text}'


class StatusRefusal(ValueError):
    """The service answered, and the answer cannot produce a status. Do not retry."""

    def __init__(self, code, text):
        super().__init__(text)
        self.code = code


def installed_cleanup_cli():
    if sys.platform == 'darwin':
        return Path('/Applications/Checklist.app/Contents/MacOS/checklist')
    return _CONTAINER_CLI if _CONTAINER_CLI.is_file() else Path('checklist')


def project_scope_arguments(repo, cli):
    # The container broker proves the registered workspace from the CLI's cwd.
    if cli == _CONTAINER_CLI:
        return {}
    return {'workspace_path': str(repo)}


def cli_payload(stdout):
    reply = json.loads(stdout)
    if not isinstance(reply, dict):
        raise StatusRefusal('INVALID_RESPONSE', 'Checklist CLI returned a non-object reply')
    error = reply.get('error')
    if error is not None:
        refusal = structured_refusal(error)
        if refusal is None:
            raise StatusRefusal('INVALID_RESPONSE', 'Checklist CLI returned an invalid refusal')
        code, message = refusal
        raise StatusRefusal(code, f'{code}: {message}')
    data = reply.get('data', reply if 'command_outcome' not in reply else None)
    if not isinstance(data, dict):
        raise StatusRefusal('INVALID_RESPONSE', 'Checklist CLI did not return data')
    return data


def cli_call(repo, cli, method, arguments, timeout=60):
    command = [str(cli), 'call', method, json.dumps(arguments)]
    try:
        result = subprocess.run(command, cwd=repo, stdin=subprocess.DEVNULL,
                                capture_output=True, text=True, check=True, timeout=timeout)
    except subprocess.CalledProcessError as error:
        raise CLICallError(error.returncode, command[:3], error.output, error.stderr) from error
    return cli_payload(result.stdout)


def error_code(error):
    return getattr(error, 'code', None) if isinstance(error, (CLICallError, StatusRefusal)) else None


def is_refusal(error):
    """True for a definite answer. A missing code (a killed CLI, a timeout, a bad reply) can still be startup."""
    code = error_code(error)
    return bool(code) and code not in UNREADY_CODES


class ServiceReadiness:
    """Retry the health probe while a newly installed service starts.

    The CLI reader must use ``call_timeout`` before *each* subprocess so a stuck
    call, project resolution and multiple ticket reads share the same deadline.
    Only an unready service is retried: a definite refusal stops at once (CL-372).
    Once the probe succeeds, ordinary status errors are returned immediately,
    and all reads share ``total_seconds``, because the installer waits for them.
    This object never writes release markers or changes service data.
    """

    def __init__(self, timeout_seconds=60.0, retry_interval_seconds=1.0,
                 clock=time.monotonic, sleep=time.sleep, report=None, total_seconds=None):
        if timeout_seconds <= 0 or retry_interval_seconds <= 0:
            raise ValueError('service readiness timeout and retry interval must be positive')
        self.timeout_seconds = timeout_seconds
        self.total_seconds = timeout_seconds + (TOTAL_READ_SECONDS - 60.0) if total_seconds is None else total_seconds
        self.retry_interval_seconds = retry_interval_seconds
        self.clock = clock
        self.sleep = sleep
        self.report = report or (lambda event: print(json.dumps(event, sort_keys=True), flush=True))
        self.started = None
        self.ready = False
        self.failure = None
        self.attempts = 0
        self.waited_seconds = 0.0

    def _remaining(self):
        return max(0.0, self.timeout_seconds - (self.clock() - self.started))

    def _total_remaining(self):
        return max(0.0, self.total_seconds - (self.clock() - self.started))

    def _budget_error(self):
        return TimeoutError(f'status reads did not finish within {self.total_seconds:g} seconds')

    def call_timeout(self):
        """The next CLI call's budget, including a shared startup deadline."""
        if self.ready:
            remaining = self._total_remaining()
            if remaining <= 0:
                raise self._budget_error()
            return min(60.0, remaining)
        if self.started is None:
            self.started = self.clock()
        remaining = self._remaining()
        if remaining <= 0:
            raise TimeoutError('new service did not become ready within '
                               f'{self.timeout_seconds:g} seconds')
        # A hung first CLI must leave time for another readiness attempt.
        return min(10.0, remaining)

    def _report(self, status, error=None, code=None):
        self.waited_seconds = max(0.0, self.clock() - self.started)
        event = {'action': 'release_done_service_wait', 'status': status,
                 'waited_seconds': round(self.waited_seconds, 3), 'attempts': self.attempts}
        if error is not None:
            event['reason'] = str(error)
        if code:
            event['code'] = code
        self.report(event)

    def _wait(self, probe):
        if self.started is None:
            self.started = self.clock()
        while True:
            self.attempts += 1
            try:
                result = probe()
            except READ_ERRORS as error:
                if is_refusal(error):
                    self.failure = error
                    self._report('refused', error, error_code(error))
                    raise
                remaining = self._remaining()
                if remaining <= 0:
                    self.failure = TimeoutError('new service did not become ready within '
                                                f'{self.timeout_seconds:g} seconds: {error}')
                    self._report('unavailable', self.failure, error_code(error))
                    raise self.failure from error
                self.sleep(min(self.retry_interval_seconds, remaining))
                # Do not start another reader call after the deadline.
                if self._remaining() <= 0:
                    self.failure = TimeoutError('new service did not become ready within '
                                                f'{self.timeout_seconds:g} seconds: {error}')
                    self._report('unavailable', self.failure, error_code(error))
                    raise self.failure from error
            else:
                self.ready = True
                self._report('ready')
                return result

    def read(self, reader, keys, *, probe=None):
        if self.failure is not None:
            raise self.failure
        if not self.ready:
            if probe is None:
                return self._wait(lambda: reader(keys))
            self._wait(probe)
        if self._total_remaining() <= 0:
            self.failure = self._budget_error()
            self._report('read_budget_exhausted', self.failure)
            raise self.failure
        try:
            return reader(keys)
        except READ_ERRORS as error:
            self.failure = error
            raise
