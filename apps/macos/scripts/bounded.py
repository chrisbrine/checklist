#!/usr/bin/env python3
"""Run one build or smoke command with a deadline and an owned process group."""
from contextlib import contextmanager
import fcntl
import os
from pathlib import Path
import signal
import subprocess
import sys
import time


LANE = Path(__file__).resolve().parent.parent / ".build"


@contextmanager
def swift_lane(lane):
    lane.mkdir(exist_ok=True)
    with (lane / ".checklist-swift.lock").open("a") as lock:
        try:
            fcntl.flock(lock.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            raise ValueError("Another Swift command owns the build lane; retry after it exits") from None
        # A build in its own process group must keep the lane if its caller dies.
        descriptors = [lock.fileno()]
        if deployment := os.environ.get("FLEET_CHECKLIST_MAC_LEASE_FD"):
            descriptors.append(int(deployment))
        yield tuple(descriptors)


def run_bounded(timeout, command, *, cwd=None, lock_fds=()):
    started = time.monotonic()
    process = subprocess.Popen(command, cwd=cwd, start_new_session=True, pass_fds=lock_fds)
    try:
        return process.wait(timeout=timeout)
    except (subprocess.TimeoutExpired, KeyboardInterrupt):
        if process.poll() is None:
            os.killpg(process.pid, signal.SIGTERM)
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            os.killpg(process.pid, signal.SIGKILL)
            process.wait()
        print("Deadline reached or interrupted", file=sys.stderr)
        return 124
    finally:
        print(f"Elapsed {time.monotonic() - started:.2f} s", file=sys.stderr)


def main():
    timeout = float(sys.argv[1])
    command = sys.argv[2:]
    try:
        with swift_lane(LANE) as lock_fds:
            return run_bounded(timeout, command, lock_fds=lock_fds)
    except ValueError as error:
        print(error, file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
