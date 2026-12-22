"""Run the actual PG and Compose traps against a private fake Docker daemon."""

import os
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
        echo started > "$FIX/state"
        [[ $MODE != start-failed ]] || exit 14 ;;
    "exec "*) exit 0 ;;
    "container ls")
        [[ $* == *label=org.checklist.test.pg-run=checklist-pg-* ]] || exit 99
        if [[ $(cat "$FIX/state") == started ]]; then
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
    bulk-dir) [[ $4 == --new ]] && mkdir "$FIX/$5" && echo "$FIX/$5" ;;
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
