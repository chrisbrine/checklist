"""Select the isolated source gate without writing shared runner files."""

import os
from pathlib import Path
import sys


def replace_once(text, old, new):
    if text.count(old) != 1:
        raise SystemExit("The shared service runner changed at " + old.splitlines()[0])
    return text.replace(old, new, 1)


def main():
    root = Path(__file__).resolve().parents[5]
    os.chdir(root)
    scripts = Path("server/scripts")
    launcher = scripts / "service-gates.sh"
    outer = replace_once(
        launcher.read_text(),
        'selection=$(./scripts/affected.sh --mode test --service-gates "$@")',
        "selection=native_capture",
    )
    outer = replace_once(
        outer, "    archive.close()",
        '    archive.close()\n    print(f"Source candidate {candidate}", file=sys.stderr)',
    )
    run_id = "run=$(uuidgen | tr '[:upper:]' '[:lower:]')"
    outer = replace_once(outer, run_id, run_id + '\necho "Source gate run $run"')
    remote = (scripts / "service-gates-remote.sh").read_text()
    remote = replace_once(remote, "has_move_import=false",
                          "has_move_import=false\nhas_native_capture=false")
    remote = replace_once(
        remote,
        "        move_import) has_s3=true;",
        "        native_capture) has_s3=true; has_db=true; has_native_capture=true ;;\n"
        "        move_import) has_s3=true;",
    )
    options = set(sys.argv[1:])
    if options - {"--clippy", "--review-only"}:
        raise SystemExit("Usage: run.py [--clippy] [--review-only]")
    remote = replace_once(
        remote, "cargo_mounts=()",
        "if $has_native_capture; then cargo_env+=(-e CHECKLIST_6D_SCRATCH=/gate-run); fi\n"
        "cargo_mounts=()",
    )
    remote = replace_once(
        remote,
        "        features=()",
        """        if [[ -v CHECKLIST_6D_SCRATCH ]]; then
            command -v git >/dev/null
            time cargo build --locked -p checklist-cli --bin checklist
            time cargo test --locked -p checklist-cli source_capture:: -- --nocapture
        fi
        features=()""",
    )
    gate_test = next(line for line in remote.splitlines()
                     if line.startswith("        time cargo test --locked --no-fail-fast"))
    if "--review-only" in options:
        remote = replace_once(
            remote, "source_capture:: -- --nocapture",
            "source_capture::snapshot::tests::linux_native_git_fixture -- --exact --nocapture",
        )
        focused = gate_test.replace("-- --nocapture", "-- --exact native_capture --nocapture")
        remote = replace_once(remote, gate_test, focused)
        gate_test = focused
    if "--clippy" in options:
        remote = replace_once(remote, gate_test, gate_test + """
        if [[ -v CHECKLIST_6D_SCRATCH ]]; then
            timeout -k 3 60 rustup component add clippy
            time cargo clippy --locked -p checklist-cli --all-targets -- -D warnings
            time cargo clippy --locked -p checklist-difftest --test native_capture -- -D warnings
        fi""")
    outer = replace_once(outer, '$(cat scripts/service-gates-remote.sh)', "$CHECKLIST_6D_REMOTE_BODY")
    os.environ.setdefault("CHECKLIST_SERVICE_GATE_LEASE_WAIT_SECONDS", "900")
    os.environ["CHECKLIST_6D_REMOTE_BODY"] = remote
    os.execvp("perl", ["perl", "-e", "alarm shift; exec @ARGV or die $!", "2400",
                       "bash", "-c", outer, str(launcher)])


if __name__ == "__main__":
    main()
