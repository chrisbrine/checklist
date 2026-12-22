"""Run the actual PG and Compose traps against a private fake Docker daemon."""

import fcntl
import os
import signal
import time
from pathlib import Path
import subprocess
import unittest

from service_gates_trash import make_fixture_dir

SCRIPTS = Path(__file__).resolve().parent
RUNNER = SCRIPTS / "disposable_pg.sh"
COMPOSE = SCRIPTS.parents[1] / "deploy/local/run-test.sh"

DOCKER = r"""
echo "$*" >> "$FIX/log"
case "$1 $2" in
    "run -d")
        if [[ $MODE == unsettled ]]; then echo pending > "$FIX/state"; exit 125; fi
        if [[ $MODE == registering ]]; then touch "$FIX/ready"; sleep 0.3; fi
        echo started > "$FIX/state"
        [[ $MODE != start-failed ]] || exit 14 ;;
    "exec "*) exit 0 ;;
    "container ls")
        [[ $* == *label=org.checklist.test.pg-run=checklist-pg-* ]] || exit 99
        if [[ -f $FIX/state && $(cat "$FIX/state") == started ]]; then
            name=$*; name=${name#*pg-run=}
            if [[ $MODE == renamed ]]; then name=renamed; fi
            printf '%064d %s\n' 1 "${name%% *}"
        fi ;;
    "container rm")
        [[ $* == "container rm --force --volumes $(printf '%064d' 1)" ]] || exit 97
        [[ $MODE != busy ]] || exit 23
        if [[ $MODE != survivor ]]; then echo gone > "$FIX/state"; fi ;;
    *) exit 96 ;;
esac
"""

COMPOSE_DOCKER = r"""
echo "$*" >> "$FIX/log"
case "$1 $2" in
    "volume ls") echo old ;;
    "volume inspect")
        echo '["old","checklist-test-00000000-0000-0000-0000-000000000001","2020-01-01T00:00:00Z"]' ;;
    "container ls"|"network ls") ;;
    "volume rm") exit 29 ;;
    *) exit 99 ;;
esac
"""


class TestDisposablePg(unittest.TestCase):
    def setUp(self):
        self.root = make_fixture_dir(self, "pg-host-")
        self.env = dict(os.environ, FIX=str(self.root), PATH=f"{self.root}:{os.environ['PATH']}")
        self.stub("docker", DOCKER)
        self.stub("fleet-trash", 'echo "trash $*" >> "$FIX/log"; [[ $MODE != refused ]]')
        self.stub("python3", r"""
case "${3-}" in
    flags) printf '%s\n' --rm --tmpfs /var/lib/postgresql:size=256m ;;
    pg-args) echo -c; echo fsync=off ;;
    bulk-dir)
        [[ $4 == --new ]] && mkdir "$FIX/$5"
        if [[ $MODE == allocating ]]; then touch "$FIX/ready"; sleep 0.3; fi
        echo "$FIX/$5" ;;
    *) exec /usr/bin/python3 "$@" ;;
esac
""")

    def stub(self, name, body):
        path = self.root / name
        path.write_text("#!/bin/bash\nset -eu\n" + body)
        path.chmod(0o755)

    def launch(self, mode, command="true"):
        result = subprocess.run(["bash", RUNNER, "--", "bash", "-c", command],
                                env=dict(self.env, MODE=mode), capture_output=True, text=True, timeout=10)
        log = (self.root / "log").read_text()
        self.assertIn("--rm --tmpfs /var/lib/postgresql:size=256m --label org.checklist.test.pg-run=", log)
        self.assertIn("dst=/fixture-pg -e PGDATA=/fixture-pg/data", log)
        if mode == "renamed":
            self.assertNotIn("container rm", log)
        else:
            self.assertIn("container rm --force --volumes", log)
        return result, log

    def test_failure_keeps_exit_and_checks_container_before_trash(self):
        result, log = self.launch("failed", 'test -n "$CHECKLIST_PG_CONTAINER" && exit 17')
        self.assertEqual(result.returncode, 17, result.stderr)
        self.assertLess(log.index("container rm"), log.rindex("container ls"))
        self.assertLess(log.rindex("container ls"), log.index("trash "))

    def test_start_failure(self):
        result, log = self.launch("start-failed")
        self.assertEqual(result.returncode, 14, result.stderr)
        self.assertIn("trash ", log)

    def test_signal(self):
        result, log = self.launch("signal", 'kill -TERM "$PPID"; exec sleep 5')
        self.assertEqual(result.returncode, 143, result.stderr)
        self.assertIn("trash ", log)

    def test_failed_removal_and_silent_survivor_keep_data(self):
        for mode in ("renamed", "busy", "survivor"):
            result, log = self.launch(mode)
            self.assertEqual(result.returncode, 1, result.stderr)
            self.assertIn("cleanup incomplete", result.stderr)
            self.assertNotIn("trash ", log)

    def test_trash_refusal_fails_a_successful_job(self):
        result, _ = self.launch("refused")
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("cleanup incomplete", result.stderr)

    def test_old_compose_volume_removal_failure_stops_before_up(self):
        self.stub("docker", COMPOSE_DOCKER)
        result = subprocess.run(["bash", COMPOSE], env=self.env, capture_output=True, text=True, timeout=10)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("volume rm old", (self.root / "log").read_text())
        self.assertIn("29", result.stderr)

    def interrupt(self, mode, command="true", group=False):
        with subprocess.Popen(["bash", RUNNER, "--", "bash", "-c", command],
                              env=dict(self.env, MODE=mode), start_new_session=True,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) as proc:
            for _ in range(300):
                if (self.root / "ready").exists():
                    break
                time.sleep(0.01)
            self.assertTrue((self.root / "ready").exists())
            (os.killpg if group else os.kill)(proc.pid, signal.SIGTERM)
            _, err = proc.communicate(timeout=6)
            self.assertEqual(proc.returncode, 143, err)
        return (self.root / "log").read_text()

    def test_interrupted_allocation_retires_private_directory(self):
        log = self.interrupt("allocating")
        self.assertIn("trash ", log)
        self.assertNotIn("run -d", log)

    def test_interrupted_create_settles_before_retirement(self):
        log = self.interrupt("registering", group=True)
        self.assertLess(log.index("container rm"), log.index("trash "))

    def test_failed_create_with_no_visible_container_retains_scratch(self):
        result = subprocess.run(["bash", RUNNER, "--", "true"], env=dict(self.env, MODE="unsettled"),
                                capture_output=True, text=True, timeout=6)
        self.assertEqual(result.returncode, 125)
        self.assertIn("Unsettled Docker create", result.stderr)
        self.assertNotIn("trash ", (self.root / "log").read_text())

    def test_nested_consumer_lock_released_before_retirement(self):
        log = self.interrupt("nested", '(exec 7>"$FIX/lease"; flock 7; touch "$FIX/ready"; exec sleep 12) & wait')
        with (self.root / "lease").open("r+") as fd:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        self.assertIn("trash ", log)
