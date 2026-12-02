from pathlib import Path
import subprocess
import unittest


REMOTE = Path(__file__).with_name("service-gates-remote.sh").read_text()
# Run the real launch, traps and cleanup with no Docker or workspace writes.
LIFECYCLE = REMOTE[REMOTE.index("started=$SECONDS"):REMOTE.index('\nmkdir -p "$root/server"')]
DOCKER_STUB = r"""
set -euo pipefail
name=checklist-gates-control-flow
runner_pid=$$
scenario=$1
owned=true
stop_attempts=0

timeout() {
    while [[ $1 != docker ]]; do shift; done
    shift
    case $1 in
        create)
            if [[ $scenario == timeout ]]; then return 124; fi
            kill -INT "$runner_pid"
            sleep 0.2
            echo registered >&2
            ;;
        ps)
            [[ $* == *"label=checklist.service-gates.run=$name"* ]]
            echo listed >&2
            if [[ $scenario == interrupt ]] && kill -0 "$!" 2>/dev/null; then return 0; fi
            if $owned; then echo owned-id; fi
            ;;
        stop)
            [[ $* == 'stop -t 2 owned-id' ]]
            stop_attempts=$((stop_attempts + 1))
            echo "stop $stop_attempts" >&3
            if [[ $scenario == retry && $stop_attempts == 2 ]]; then
                owned=false
                return 0
            fi
            return 1
            ;;
        container)
            [[ $* == 'container rm owned-id' ]]
            if [[ $scenario == interrupt ]]; then owned=false; fi
            return 1
            ;;
        *) return 99 ;;
    esac
}
exec 3>&2
"""


class ServiceGateCleanupTests(unittest.TestCase):
    def run_lifecycle(self, scenario, command):
        return subprocess.run(
            ["bash", "-c", f"{DOCKER_STUB}\n{LIFECYCLE}\n{command}", "--", scenario],
            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, timeout=12,
        )

    def test_interrupt_waits_for_registration_before_listing(self):
        result = self.run_lifecycle("interrupt", "create_container --name cargo")
        self.assertEqual(result.returncode, 130, result.stdout)
        self.assertEqual(result.stdout.splitlines()[:5], [
            "registered", "listed", "stop 1", "listed", "Disposable containers removed.",
        ])

    def test_failed_stop_is_retried_while_an_owned_container_remains(self):
        result = self.run_lifecycle("retry", "exit 42")
        self.assertEqual(result.returncode, 42, result.stdout)
        self.assertEqual(result.stdout.splitlines()[:6], [
            "listed", "stop 1", "listed", "stop 2", "listed", "Disposable containers removed.",
        ])

    def test_timed_out_creation_cannot_confirm_cleanup_from_empty_listing(self):
        result = self.run_lifecycle("timeout", "owned=false; create_container --name cargo")
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn("listed", result.stdout)
        self.assertIn("Could not verify container creation", result.stdout)
        self.assertNotIn("Disposable containers removed.", result.stdout)


if __name__ == "__main__":
    unittest.main()
