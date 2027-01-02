"""Build a self-contained service payload from a reviewed warm release."""
import argparse
import hashlib
import json
import shutil
import subprocess
import tarfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[1]
SOURCES = ("client", "database", "provision", "runtime", "services", "check")
BINARIES = ("checklist-server", "checklist-transfer-edge", "checklist-guard", "age-keygen")


def grant_contract():
    text = (REPO / "deploy/nalgrove/README.md").read_text()
    section = text.split("### Initialize or migrate the intended target", 1)[1]
    sql = section.split("```sql\n", 1)[1].split("```", 1)[0]
    if not sql.startswith("BEGIN;") or not sql.endswith("COMMIT;\n"):
        raise ValueError("missing migration grant contract")
    return sql


def verify_images(archive):
    expected = {line.split("@")[1] for line in
                (HERE / "compose.yaml").read_text().splitlines() if "@sha256:" in line}
    with tarfile.open(archive, "r:") as tar:
        def blob(ref):
            name = "blobs/" + ref["digest"].replace(":", "/")
            with tar.extractfile(name) as stream:
                data = stream.read()
            if "sha256:" + hashlib.sha256(data).hexdigest() != ref["digest"]:
                raise ValueError("corrupt image layer")
            return data

        index = json.load(tar.extractfile("index.json"))["manifests"]
        if len(index) != 3 or {x["digest"] for x in index} != expected:
            raise ValueError("offline images do not match the runtime")
        for ref in index:
            entries = json.loads(blob(ref))["manifests"]
            linux = next(m for m in entries if m["platform"]["architecture"] == "amd64"
                         and m["platform"]["os"] == "linux")
            manifest = json.loads(blob(linux))
            blob(manifest["config"])
            for layer in manifest["layers"]:
                blob(layer)


def stage(binaries, out, key):
    verify_images(binaries / "images.tar")
    out.mkdir()
    shutil.copyfile(binaries / "images.tar", out / "images.tar")
    (out / "source").mkdir()
    for name in BINARIES:
        shutil.copyfile(binaries / name, out / name)
        (out / name).chmod(0o755)
    for name in SOURCES:
        shutil.copyfile(HERE / f"{name}.py", out / "source" / f"{name}.py")
    (out / "grants.sql").write_text(grant_contract())
    for name in ("compose.yaml", "launch.py", "qualify.sh", "README.md"):
        shutil.copyfile(HERE / name, out / name)
    files = {}
    for path in sorted(out.rglob("*")):
        if path.is_file():
            with path.open("rb") as stream:
                files[str(path.relative_to(out))] = hashlib.file_digest(stream, "sha256").hexdigest()
    for path in out.rglob("*"):
        path.chmod(0o755 if path.is_dir() or path.name in BINARIES else 0o644)
    out.chmod(0o755)
    (out / "manifest").write_text(json.dumps(files, sort_keys=True))
    subprocess.run(["openssl", "pkeyutl", "-sign", "-rawin", "-inkey", key,
                    "-in", out / "manifest", "-out", out / "signature"], check=True)
    for name in ("signature", "manifest"):
        (out / name).chmod(0o644)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    for argument in ("binaries", "out", "key"):
        parser.add_argument(argument, type=Path)
    stage(**vars(parser.parse_args()))
