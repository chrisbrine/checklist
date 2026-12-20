#!/usr/bin/env python3
"""Admit one heavy disposable test job at a time per host (CL-775).

Usage: heavy-job [--label NAME] [--timeout SECONDS] [--record FILE] -- COMMAND [ARGS...]
       heavy-job --check

The launcher waits, without holding anything, until host I/O pressure
(/proc/pressure/io some avg10 and avg60), memory pressure and memory/swap
headroom are within the per-host budget in heavy_budget.json and no deploy run
is active. Then it takes the host-wide lock (an flock on the budget's
lock_path), checks again under the lock (releasing it and waiting again if
anything changed) and runs COMMAND while holding the lock. It logs
wait and run times in Vancouver time. Heavy jobs are fixture loads or seeds
over about 1 GB or 1 M rows, migration rehearsals on large stores, Garage
stress runs, multi-GB copies and large CREATE DATABASE ... TEMPLATE batches.
Ordinary unit, affected and service-gate tests and cargo builds never use it.

Exit status: COMMAND's status; 75 when the lock or headroom did not arrive
before the timeout (nothing ran); 2 when the launcher refuses to start
(no command, invalid budget, unreadable pressure files or lock path).
"""

import argparse
import fcntl
import json
import os
import signal
import subprocess
import sys
import time

import heavy_budget
import heavy_deploy
import heavy_pressure
from heavy_budget import stamp

HELD_ENV = "CHECKLIST_HEAVY_JOB_HELD"
EXIT_TIMEOUT = 75
EXIT_REFUSED = 2
LOG_EVERY_SECONDS = 60


class Refused(RuntimeError):
    """The launcher cannot judge or take the lock; nothing ran."""


class TimedOut(RuntimeError):
    """The lock or headroom did not arrive in time; nothing ran."""


def release(fd):
    """Release the heavy-job lock; a later waiter must not name this job as the holder."""
    os.ftruncate(fd, 0)
    os.close(fd)


class Admission:
    """Headroom wait and lock with injectable clock, sleep and /proc root.

    The lock is never held while waiting on host pressure, memory headroom or
    an active deploy run: admit() waits first, then locks and re-checks, and
    releases the lock again if the conditions changed meanwhile. A deploy run
    that publishes its active status before taking the lock (CL-777) therefore
    never waits behind a heavy job that is itself waiting for that deploy.
    """

    def __init__(self, budget, label, timeout, *, clock=time.time, sleep=time.sleep, log=None):
        self.budget, self.label, self.timeout = budget, label, timeout
        self.proc_root, self.clock, self.sleep = budget["proc_root"], clock, sleep
        self.log = log or (lambda text: print(text, file=sys.stderr, flush=True))
        self.started = clock()
        self.deadline = self.started + timeout
        self.last_log = {}

    def say(self, text):
        self.log(f"heavy-job {stamp(self.clock())} [{self.label}] {text}")

    def say_every(self, key, text):
        now = self.clock()
        if self.last_log.get(key) != text or now - self.last_log.get(key + "@", 0) >= LOG_EVERY_SECONDS:
            self.last_log[key], self.last_log[key + "@"] = text, now
            self.say(text)

    def pause(self, reason):
        remaining = self.deadline - self.clock()
        if remaining <= 0:
            raise TimedOut(f"{reason}; gave up after {int(self.clock() - self.started)} s")
        self.sleep(min(float(self.budget["poll_seconds"]), remaining))

    def open_lock(self):
        path = self.budget["lock_path"]
        try:
            fd = os.open(path, os.O_RDWR | os.O_CREAT | os.O_CLOEXEC, 0o666)
        except OSError as error:
            raise Refused(f"cannot open lock {path}: {error}") from error
        try:
            os.fchmod(fd, 0o666)  # studio and root share one lock file
        except PermissionError:
            pass
        return fd

    def acquire(self):
        fd = self.open_lock()
        while True:
            try:
                fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                break
            except BlockingIOError:
                holder = os.pread(fd, 512, 0).decode(errors="replace").strip() or "unknown holder"
                self.say_every("lock", f"waiting for {self.budget['lock_path']} held by {holder}")
                try:
                    self.pause("the heavy-job lock stayed busy")
                except TimedOut:
                    os.close(fd)
                    raise
        holder = {"label": self.label, "pid": os.getpid(), "uid": os.getuid(), "since": stamp(self.clock())}
        os.ftruncate(fd, 0)
        os.pwrite(fd, (json.dumps(holder) + "\n").encode(), 0)
        self.say(f"lock held after {int(self.clock() - self.started)} s")
        return fd

    def current(self):
        """Return the host reading and every reason to wait right now."""
        try:
            reading = heavy_pressure.read_host(self.proc_root)
        except heavy_pressure.PressureError as error:
            raise Refused(str(error)) from error
        return reading, blockers(self.budget, reading, self.clock())

    def wait_for_headroom(self):
        """Wait, without the lock, until pressure, headroom and deploy state allow a job."""
        while True:
            reading, found = self.current()
            if not found:
                return reading
            self.say_every("headroom", "waiting: " + "; ".join(found))
            self.pause("the host stayed outside the budget (" + "; ".join(found) + ")")

    def admit(self):
        """Return (lock fd, reading): wait unlocked, lock, re-check under the lock."""
        while True:
            self.wait_for_headroom()
            fd = self.acquire()
            try:
                reading, found = self.current()
            except Refused:
                release(fd)
                raise
            if not found:
                self.say(f"admitted: {heavy_pressure.describe(reading)}")
                return fd, reading
            release(fd)
            self.say("released the lock again: " + "; ".join(found))
            self.pause("the host stayed outside the budget (" + "; ".join(found) + ")")


def blockers(budget, reading, now=None):
    """Return every reason to wait: host pressure, headroom and an active deploy run."""
    found = heavy_pressure.blockers(budget, reading)
    deploy = heavy_deploy.blocker(budget, now)
    return found + [deploy] if deploy else found


def run_command(command, lock_fd, label):
    """Run command holding lock_fd; forward termination signals; return status."""
    env = dict(os.environ, **{HELD_ENV: label})
    try:
        child = subprocess.Popen(command, env=env, pass_fds=(lock_fd,) if lock_fd is not None else ())
    except OSError as error:
        raise Refused(f"cannot start {command[0]}: {error}") from error
    forwarded = {}

    def forward(signum, _frame):
        child.send_signal(signum)

    # A terminal Ctrl-C already reaches the child in the same process group;
    # the launcher keeps holding the lock until the child exits.
    forwarded[signal.SIGINT] = signal.signal(signal.SIGINT, lambda *_: None)
    for signum in (signal.SIGTERM, signal.SIGHUP):
        forwarded[signum] = signal.signal(signum, forward)
    try:
        status = child.wait()
    finally:
        for signum, handler in forwarded.items():
            signal.signal(signum, handler)
    return 128 - status if status < 0 else status


def record(path, entry):
    if path:
        with open(path, "a", encoding="utf-8") as stream:
            stream.write(json.dumps(entry) + "\n")


def admit_and_run(args, budget, admission):
    fd, reading = admission.admit()
    try:
        waited = admission.clock() - admission.started
        began = admission.clock()
        admission.say(f"starting {' '.join(args.command)}")
        status = run_command(args.command, fd, args.label)
        ran = admission.clock() - began
    finally:
        release(fd)
    admission.say(f"finished status {status}; waited {waited:.0f} s, ran {ran:.0f} s "
                  f"({stamp(began)} to {stamp(began + ran)})")
    record(args.record, {
        "label": args.label, "host": budget["host"], "command": args.command, "status": status,
        "wait_seconds": round(waited, 1), "run_seconds": round(ran, 1),
        "started": stamp(began), "finished": stamp(began + ran), "admitted_reading": reading,
    })
    return status


def check(budget):
    """Print the current readings and whether a job would be admitted now."""
    reading = heavy_pressure.read_host(budget["proc_root"])
    found = blockers(budget, reading)
    print(f"{stamp()} {budget['host']}: {heavy_pressure.describe(reading)}")
    print("would wait: " + "; ".join(found) if found else "would admit")
    return 1 if found else 0


def parse_args(argv):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--label", help="name shown in logs and to waiting jobs (default: the command)")
    parser.add_argument("--timeout", type=float, help="seconds to wait for the lock and headroom")
    parser.add_argument("--record", help="append a JSON line with wait and run times to this file")
    parser.add_argument("--check", action="store_true", help="print readings and exit (no lock)")
    parser.add_argument("command", nargs=argparse.REMAINDER, help="-- COMMAND [ARGS...]")
    args = parser.parse_args(argv)
    if args.command[:1] == ["--"]:
        args.command = args.command[1:]
    args.label = args.label or (os.path.basename(args.command[0]) if args.command else "check")
    return args


def main(argv=None, env=None):
    args = parse_args(sys.argv[1:] if argv is None else argv)
    env = os.environ if env is None else env
    try:
        budget = heavy_budget.load(env)
        if args.check:
            return check(budget)
        if not args.command:
            raise Refused("no command given (heavy-job [options] -- COMMAND [ARGS...])")
        if env.get(HELD_ENV):
            print(f"heavy-job {stamp()} [{args.label}] already admitted as {env[HELD_ENV]}; running inside it",
                  file=sys.stderr, flush=True)
            return run_command(args.command, None, args.label)
        timeout = args.timeout if args.timeout is not None else float(budget["wait_timeout_seconds"])
        return admit_and_run(args, budget, Admission(budget, args.label, timeout))
    except (Refused, heavy_budget.BudgetError, heavy_pressure.PressureError) as error:
        print(f"heavy-job {stamp()} refused: {error}", file=sys.stderr)
        return EXIT_REFUSED
    except TimedOut as error:
        print(f"heavy-job {stamp()} [{args.label}] timed out, nothing ran: {error}", file=sys.stderr)
        return EXIT_TIMEOUT


if __name__ == "__main__":
    raise SystemExit(main())
