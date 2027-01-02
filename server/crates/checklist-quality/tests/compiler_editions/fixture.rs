use super::CRATE;
use std::fs;
use std::path::{Path, PathBuf};

pub(super) fn fixture(name: &str, edition: &str, targets: &str) -> PathBuf {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir()
        .join(format!(
            "checklist-quality-{name}-{}-{nonce}",
            std::process::id()
        ))
        .join("repo");
    fs::create_dir(root.parent().unwrap()).unwrap();
    for directory in ["quality/crates.d", "quality/moves"] {
        fs::create_dir_all(root.join(directory)).unwrap();
    }
    write(
        &root,
        "apps/macos/Package.swift",
        "let package = Package(targets: [])\n",
    );
    write(&root, "quality/exceptions.toml", "entries = []\n");
    crate_map(&root, "", "");
    workspace(&root, "", "");
    write(
        &root,
        "server/crates/checklist-dev-features/Cargo.toml",
        "[package]\nname = 'checklist-dev-features'\nversion = '0.0.0'\nedition = '2024'\n\
         [[example]]\nname = 'unify'\nrequired-features = ['unify-example']\n\
         [features]\nunify-example = []\ndifftest-fixture = []\n",
    );
    write(
        &root,
        "server/crates/checklist-dev-features/examples/unify.rs",
        "fn main() {}\n",
    );
    write(
        &root,
        &format!("{CRATE}/Cargo.toml"),
        &format!(
            "[package]\nname = 'checklist-difftest'\nversion = '0.0.0'\nedition = '{edition}'\n\
             \n[features]\nassembled-3i = []\n{targets}"
        ),
    );
    write(
        &root,
        &format!("{CRATE}/src/lib.rs"),
        "mod consumer;\npub fn entry() {}\n",
    );
    write(
        &root,
        &format!("{CRATE}/src/consumer.rs"),
        "const _: fn() = super::entry;\n",
    );
    root
}

pub(super) fn workspace(root: &Path, extra_members: &str, exclusions: &str) {
    write(
        root,
        "server/Cargo.toml",
        &format!(
            "[workspace]\nmembers = ['crates/checklist-difftest', 'crates/checklist-dev-features'{extra_members}]\n\
             {exclusions}resolver = '2'\n"
        ),
    );
}

pub(super) fn crate_map(root: &Path, additional_rows: &str, edges: &str) {
    write(
        root,
        "docs/server/architecture.md",
        &format!(
            "<!-- quality-crate-map -->\n| Crate | Area | Edges |\n|---|---|---|\n\
             | checklist-dev-features | Fixture | |\n\
             | checklist-difftest | Fixture | {edges} |\n{additional_rows}<!-- /quality-crate-map -->\n"
        ),
    );
}

pub(super) fn write(root: &Path, path: &str, source: &str) {
    let file = root.join(path);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, source).unwrap();
}

#[cfg(unix)]
fn write_cargo_env_shim(root: &Path) -> (std::ffi::OsString, PathBuf) {
    use std::os::unix::fs::PermissionsExt;

    let shim_dir = root.join("shim-bin");
    fs::create_dir_all(&shim_dir).unwrap();
    let log_path = root.join("cargo-env.log");
    let shim_path = shim_dir.join("cargo");
    let script = format!(
        "#!/bin/sh\n\
         printf 'SUBCMD=%s\\n' \"$1\" >> \"{}\"\n\
         env | grep -E '^(CARGO_PKG_|CARGO_MANIFEST_|CARGO_CRATE_NAME=|CARGO_BIN_NAME=|CARGO_BIN_EXE_|CARGO_PRIMARY_PACKAGE=|CARGO_TARGET_TMPDIR=|CARGO_CFG_|CARGO_FEATURE_|CARGO_DEP_|OUT_DIR=)' >> \"{}\" || true\n\
         exec \"{}\" \"$@\"\n",
        log_path.display(),
        log_path.display(),
        env!("CARGO"),
    );
    fs::write(&shim_path, script).unwrap();
    fs::set_permissions(&shim_path, fs::Permissions::from_mode(0o755)).unwrap();
    let existing = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
        .unwrap_or_default();
    let joined = std::env::join_paths(std::iter::once(shim_dir).chain(existing)).unwrap();
    (joined, log_path)
}

#[cfg(unix)]
#[test]
fn quality_cargo_children_strip_package_and_manifest_env_vars() {
    let root = fixture("cargo-env-strip", "2024", "");
    write(&root, "quality/baseline.toml", "entries = []\n");
    write(
        &root,
        &format!("{CRATE}/build.rs"),
        "fn main() {\n\
         println!(\"cargo:rerun-if-env-changed=CARGO_PKG_NAME\");\n\
         println!(\"cargo:rerun-if-env-changed=CARGO_PKG_VERSION_MAJOR\");\n\
         println!(\"cargo:rerun-if-env-changed=CARGO_MANIFEST_DIR\");\n\
         println!(\"cargo:rerun-if-env-changed=CARGO_MANIFEST_PATH\");\n\
         }\n",
    );
    super::lock(&root);
    super::prime(&root, &[]);
    let (joined_path, log_path) = write_cargo_env_shim(&root);
    let output = std::process::Command::new(super::CHECKER)
        .arg("--root")
        .arg(&root)
        .args(["--collect-clippy", "--strict-clippy"])
        .env("PATH", joined_path)
        .env("CARGO_TARGET_DIR", root.join("server/target"))
        .env("CARGO_NET_OFFLINE", "true")
        .env("CARGO_PKG_NAME", "leaked-package")
        .env("CARGO_PKG_VERSION", "9.9.9")
        .env("CARGO_PKG_VERSION_MAJOR", "9")
        .env("CARGO_MANIFEST_DIR", root.join("leaked-manifest-dir"))
        .env("CARGO_MANIFEST_PATH", root.join("leaked/Cargo.toml"))
        .env("CARGO_MANIFEST_LINKS", "leaked_links")
        .env("CARGO_PRIMARY_PACKAGE", "1")
        .env("CARGO_TARGET_TMPDIR", root.join("leaked-tmp"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let logged = fs::read_to_string(&log_path).unwrap();
    assert!(logged.contains("SUBCMD=metadata\n"), "{logged}");
    assert!(logged.contains("SUBCMD=clippy\n"), "{logged}");
    assert!(logged.contains("SUBCMD=clean\n"), "{logged}");
    let leaked: Vec<_> = logged
        .lines()
        .filter(|line| !line.starts_with("SUBCMD="))
        .collect();
    assert!(
        leaked.is_empty(),
        "Cargo child processes inherited leaked env vars: {leaked:?}"
    );
}
