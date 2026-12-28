#!/usr/bin/env python3
"""The gates that affected.py registers and the gates that the runner accepts stay the same (CL-819)."""

import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from shutil import copy2

sys.path.insert(0, str(Path(__file__).resolve().parent))
from affected import SERVICE_GATES

SCRIPTS = Path(__file__).resolve().parent
RUNNER = SCRIPTS / "service-gates-remote.sh"
# The runner still accepts the differential harness. affected.py runs it as an
# ordinary Cargo test target and never selects it as a service gate.
RUNNER_ONLY = {"harness"}
# What the runner must start or build for each input a gate reads.
PROVIDES = {
    "CHECKLIST_TEST_DATABASE_URL": "has_db",
    "CHECKLIST_TEST_S3_ADDR": "has_s3",
    "CHECKLIST_3I_SERVER": "has_assembly",
    "CHECKLIST_3I_SCRATCH": "has_assembly",
    "CHECKLIST_3I_S3_ACCESS_FILE": "has_assembly",
    "CHECKLIST_3I_S3_SECRET_FILE": "has_assembly",
    "CHECKLIST_3I_GARAGE_IMAGE_ID": "has_assembly",
    "CHECKLIST_3I_GARAGE_CONFIG": "has_assembly",
    "CHECKLIST_4B_PG_TOOLS": "has_pg_tools",
    "CHECKLIST_5B_SHIM": "has_client",
    "CHECKLIST_6A_SCRATCH": "has_native_cli",
    "CHECKLIST_6D_SCRATCH": "has_native_capture",
}


def configure_gates():
    text = RUNNER.read_text()
    start = text.index("\nconfigure_gates() {\n") + 1
    return text[start:text.index("\n}\n", start) + 3]


def accepted_gates():
    """Every name in the runner's own case, whose last label refuses all other names."""
    block = configure_gates().split("    case $gate in\n", 1)[1].split("\n    esac\n", 1)[0]
    labels = re.findall(r"^        (\S+)\)", block, re.M)
    if labels.pop() != "*":
        raise AssertionError("the runner's gate list must end by refusing unknown names")
    return [name for label in labels for name in label.split("|")]


def write_script(path, body):
    path.write_text(f"#!/usr/bin/env bash\n{body}\n")
    path.chmod(0o755)


def validate_gate_inputs(service_gates, provided, provides=PROVIDES):
    """Return every gate input unknown to PROVIDES or unprovided by configure_gates."""
    errors = []
    for gate, inputs in sorted(service_gates.items()):
        for name in inputs:
            if name not in provides:
                errors.append(f"{gate}: input {name} is not listed in PROVIDES")
            elif f"{provides[name]}=true" not in provided.get(gate, ""):
                errors.append(f"{gate}: runner does not set {provides[name]} for {name}")
    return errors


class RegisteredGateTests(unittest.TestCase):
    def test_runner_and_affected_list_the_same_gates(self):
        accepted = accepted_gates()
        self.assertCountEqual(accepted, set(accepted), "a gate has two labels in configure_gates")
        self.assertEqual(sorted(set(SERVICE_GATES) - set(accepted)), [],
                         "registered in affected.py, refused by service-gates-remote.sh")
        self.assertEqual(sorted(set(accepted) - set(SERVICE_GATES)), sorted(RUNNER_ONLY),
                         "accepted by service-gates-remote.sh, not registered in affected.py")

    def test_runner_provides_the_inputs_that_each_gate_reads(self):
        flags = sorted(set(PROVIDES.values()))
        script = configure_gates() + 'for name; do\nconfigure_gates "$name"\necho "$name ' + (
            " ".join(f"{flag}=${flag}" for flag in flags)) + '"\ndone\n'
        result = subprocess.run(["bash", "-euc", script, "--", *sorted(SERVICE_GATES)],
                                capture_output=True, text=True, timeout=30)
        self.assertEqual(result.returncode, 0, result.stderr)
        provided = {line.split()[0]: line for line in result.stdout.splitlines()}
        self.assertEqual(validate_gate_inputs(SERVICE_GATES, provided), [])
        for gate, inputs in SERVICE_GATES.items():
            if inputs == ("CHECKLIST_TEST_DATABASE_URL",):
                self.assertIn("has_s3=false", provided[gate], gate)

    def test_unlisted_gate_input_fails_provides_validation(self):
        provided = {"activity": "activity has_db=true"}
        synthetic = {"activity": ("CHECKLIST_TEST_DATABASE_URL", "CHECKLIST_UNKNOWN_GATE_INPUT")}
        errors = validate_gate_inputs(synthetic, provided)
        self.assertEqual(
            errors,
            ["activity: input CHECKLIST_UNKNOWN_GATE_INPUT is not listed in PROVIDES"],
        )


class UnknownGateTests(unittest.TestCase):
    """An unknown name stops the run before it checks, uploads, starts or builds anything."""

    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        self.calls = self.root / "calls"
        self.calls.touch()
        self.bin = self.root / "bin"
        self.bin.mkdir()
        for tool in ("ssh", "docker", "git", "python3", "flock", "cargo", "mkdir"):
            write_script(self.bin / tool, f'echo "{tool} $*" >> "{self.calls}"\nexit 9')

    def run_script(self, *command):
        return subprocess.run(command, capture_output=True, text=True, timeout=20,
                              env={"PATH": f"{self.bin}:/usr/bin:/bin"})

    def assert_refused_untouched(self, result):
        self.assertEqual(result.returncode, 2, result.stderr)
        self.assertEqual(result.stderr, "Unknown service gate: no_such_gate\n")
        self.assertEqual(self.calls.read_text(), "")

    def launch(self, selection):
        scripts = self.root / "server/scripts"
        scripts.mkdir(parents=True)
        for name in ("service-gates.sh", "service-gates-remote.sh"):
            copy2(SCRIPTS / name, scripts / name)
        write_script(scripts / "affected.sh", f"printf '%s\\n' {selection}")
        write_script(scripts / "check-quality.sh", f'echo quality >> "{self.calls}"')
        return self.run_script("bash", str(scripts / "service-gates.sh"))

    def test_launcher_refuses_before_quality_and_upload(self):
        result = self.launch("activity no_such_gate")
        self.assert_refused_untouched(result)
        self.assertEqual(result.stdout, "")

    def test_launcher_goes_on_with_known_gates(self):
        result = self.launch("activity browser_reader")
        self.assertNotIn("Unknown service gate", result.stderr)
        self.assertNotEqual(self.calls.read_text(), "", "the launcher must start its next step")

    def test_worker_refuses_a_gate_of_another_group_before_it_takes_a_slot(self):
        for role, others in (("build", ("activity", "no_such_gate")), ("test", ("no_such_gate",)), ("single", ())):
            with self.subTest(role=role):
                own = "activity" if others else "no_such_gate"
                self.assert_refused_untouched(self.run_script(
                    "bash", str(RUNNER), "/nonexistent", "run", "/nonexistent/runs/run", role, own, "--", *others))


if __name__ == "__main__":
    unittest.main()
