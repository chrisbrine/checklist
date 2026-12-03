"""Run exact service cases through service-gates.sh without changing either gate script."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shlex
import subprocess
import sys
import tarfile


SERVER = Path(__file__).resolve().parents[4]
GATES = {"activity", "authority", "backup_records", "catalog", "communication",
         "identity", "owner_slice", "parity", "projects", "review"}
CASE = re.compile(r"[A-Za-z0-9_]+(?:::[A-Za-z0-9_]+)*\Z")


def stream_frozen(directory, revision):
    directory = Path(directory)
    archive = directory / "candidate.tar"
    with (directory / "manifest.json").open("rb") as file:
        manifest = json.loads(file.read(64 * 1024))
    with archive.open("rb") as file:
        sha256 = hashlib.file_digest(file, "sha256").hexdigest()
        if manifest["candidate"] != revision or manifest["candidate_archive_sha256"] != sha256:
            raise ValueError("frozen archive does not match the Swift receipt")
        file.seek(0)
        with (tarfile.open(fileobj=file, mode="r") as source,
              tarfile.open(fileobj=sys.stdout.buffer, mode="w|") as output):
            for member in source:
                if not member.isfile() or not member.name.startswith("server/") or ".." in Path(member.name).parts:
                    raise ValueError("unexpected path in the frozen candidate")
                with source.extractfile(member) as payload:
                    output.addfile(member, payload)
            for name in ("manifest.json", "3A-result.json", "catalog.json"):
                path = directory / name
                if path.is_file() and not path.is_symlink():
                    output.add(path, arcname=f"reference/{name}", recursive=False)


def main():
    if sys.argv[1:2] == ["--stream-frozen"]:
        stream_frozen(*sys.argv[2:])
        return 0
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("gate", choices=sorted(GATES))
    parser.add_argument("cases", nargs="+")
    args = parser.parse_args()
    if not all(CASE.fullmatch(case) for case in args.cases):
        parser.error("provide exact libtest case names")
    runner = Path("scripts/service-gates.sh")
    script = (SERVER / runner).read_text()
    # Keep the current runner's upload, candidate matching, remote lease and
    # cleanup. Only broaden the local validations and provide exact selection.
    script, selections = re.subn(r"^selection=\$\(\./scripts/affected\.sh .*\)$",
                                 lambda _: f"selection='{args.gate}'", script, flags=re.M)
    if selections != 1:
        parser.error("service-gates.sh changed its affected selector")
    script = script.replace(
        "^(0|[1-9][0-9]{0,2})$", "^(0|[1-9][0-9]{0,3})$",
    ).replace("lease_wait > 900", "lease_wait > 1800").replace("0 and 900 seconds", "0 and 1800 seconds")
    script = re.sub(r"\^\(parity\|catalog\|projects\|activity\|communication\|authority\|review\)\$",
                    lambda _: "^(" + "|".join(sorted(GATES)) + ")$", script)
    reference = os.environ.get("CHECKLIST_3I_REFERENCE_DIR")
    if reference and (Path(reference) / "candidate.tar").is_file():
        original = 'source_snapshot pack "$reference_dir" "$candidate" |'
        if script.count(original) != 1:
            parser.error("service-gates.sh changed its candidate upload")
        stream = shlex.join([sys.executable, "-B", str(Path(__file__).resolve()), "--stream-frozen"])
        script = script.replace(original, f'{stream} "$reference_dir" "$candidate" |')
    env = {
        **os.environ,
        "CHECKLIST_SERVICE_GATE_LEASE_WAIT_SECONDS": "1800",
        "CHECKLIST_3I_CASES": ",".join(args.cases),
    }
    observed = set()
    with subprocess.Popen(["bash", "-c", script, str(runner)], cwd=SERVER, env=env,
                          stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True) as gate:
        for line in gate.stdout:
            print(line, end="", flush=True)
            case = re.match(r"^test (\S+) \.\.\. (.*)$", line)
            if case and not case[2].startswith("ignored"):
                observed.add(case[1])
        status = gate.wait(timeout=5)
    if status:
        return status
    missing = set(args.cases) - observed
    if missing:
        parser.error("no executed result for " + ", ".join(sorted(missing)))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
