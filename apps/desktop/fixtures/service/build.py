"""Build the loopback test driver with server features, outside native distributions."""
import os
from pathlib import Path
import shutil
import subprocess
import tomllib

HERE = Path(__file__).resolve().parent
SERVER = HERE.parents[3] / "server"
CRATES = SERVER / "crates"
WORK = Path(os.environ["TMPDIR"]) / "desktop-service"
WORK.mkdir(exist_ok=True)
workspace = (SERVER / "Cargo.toml").read_text()
manifest = ['[package]', 'name = "desktop-service-test"', 'version = "0.1.0"',
            'edition = "2024"', '[[bin]]', 'name = "desktop-service-test"',
            f'path = "{HERE / "main.rs"}"', '[dependencies]']
for name in ("api-http", "api-registry", "domain", "server", "store-core", "store-runtime",
             "store-events", "store-migrations", "store-admission", "object-operations", "transfer-edge", "store-media-service"):
    path = CRATES / ("checklist-" + name)
    package = tomllib.loads((path / "Cargo.toml").read_text())
    feature = ', features = ["difftest-fixture"]' if "difftest-fixture" in package.get("features", {}) else ""
    manifest.append(f'{package["package"]["name"]} = {{ path = "{path}"{feature} }}')
for line in workspace.splitlines():
    if line.split(" = ")[0] in {"futures-util", "axum", "axum-server", "tokio", "sqlx", "rustls", "rcgen",
                                 "uuid", "reqwest", "serde_json"}:
        manifest.append(line)
manifest.append(workspace[workspace.index("[profile.dev]"):])
(WORK / "Cargo.toml").write_text("\n".join(manifest))
shutil.copyfile(SERVER / "Cargo.lock", WORK / "Cargo.lock")
os.environ.update(SQLX_OFFLINE="true", SQLX_OFFLINE_DIR=str(SERVER / ".sqlx"))
subprocess.run(["cargo", "build", "--offline", "-j", "4", "--target-dir", str(SERVER / "target")],
               cwd=WORK, check=True)
