use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use sha2::{Digest, Sha256};

const CHECKER: &str = env!("CARGO_BIN_EXE_checklist-quality");
const CRATE: &str = "server/crates/checklist-difftest";
const CAP_RULE: &str = "rust-expect:unsafe_op_in_unsafe_fn";
const UNSAFE_OPERATIONS: &str = r#"
#[expect(unsafe_op_in_unsafe_fn, reason = "fixture cap")]
unsafe fn read_twice(pointer: *const u8) -> u8 {
    pointer.read() + pointer.read()
}

fn main() {
    let byte = 1;
    std::hint::black_box(unsafe { read_twice(&raw const byte) });
}
"#;

#[test]
fn package_edition_supplies_the_compiler_defaults() {
    let root = fixture("package", "2024", "");
    write(&root, &format!("{CRATE}/src/lib.rs"), &library());
    assess(&root, "src/lib.rs");
}

#[test]
fn library_target_edition_supplies_the_compiler_defaults() {
    let root = fixture("library", "2021", "\n[lib]\nedition = '2024'\n");
    write(&root, &format!("{CRATE}/src/lib.rs"), &library());
    assess(&root, "src/lib.rs");
}

#[test]
fn build_script_uses_its_edition_when_the_library_overrides_it() {
    let root = fixture("build-script", "2024", "\n[lib]\nedition = '2021'\n");
    write(&root, &format!("{CRATE}/build.rs"), UNSAFE_OPERATIONS);
    assess(&root, "build.rs");
}

#[test]
fn mixed_editions_keep_their_own_compiler_defaults() {
    let legacy = "server/crates/legacy";
    let root = fixture(
        "mixed",
        "2024",
        "\n[dependencies]\nlegacy = { path = '../legacy' }\n",
    );
    write(
        &root,
        "server/Cargo.toml",
        "[workspace]\nmembers = ['crates/checklist-difftest', 'crates/legacy']\nresolver = '2'\n",
    );
    crate_map(&root, "| legacy | Fixture | |\n", "legacy");
    write(
        &root,
        &format!("{legacy}/Cargo.toml"),
        "[package]\nname = 'legacy'\nversion = '0.0.0'\nedition = '2015'\n",
    );
    write(&root, &format!("{legacy}/src/lib.rs"), &library());
    write(
        &root,
        &format!("{legacy}/src/consumer.rs"),
        "const _: fn() = super::entry;\n",
    );
    write(
        &root,
        &format!("{CRATE}/src/lib.rs"),
        "mod consumer;\npub fn entry() { legacy::entry(); }\n",
    );
    check(
        &root,
        "entries = [{rule = 'rust-expect:unsafe_op_in_unsafe_fn', subject = 'server/crates/legacy/src/lib.rs::read_twice', cap = 1}]\n",
        "0 failures",
        true,
    );
}

#[test]
fn clippy_runs_on_workspace_build_dependencies_and_proc_macros() {
    let root = fixture(
        "member-host-units",
        "2024",
        "\n[dependencies]\nmacro-helper = { path = '../macro-helper' }\n\
         [build-dependencies]\nbuild-helper = { path = '../build-helper' }\n",
    );
    crate_map(
        &root,
        "| build-helper | Fixture | |\n| macro-helper | Fixture | |\n",
        "build-helper, macro-helper",
    );
    for (package, target, source) in [
        ("build-helper", "", "pub fn configure() {}"),
        (
            "macro-helper",
            "\n[lib]\nproc-macro = true\n",
            "use proc_macro::TokenStream;\n#[proc_macro]\npub fn empty(input: TokenStream) -> TokenStream { input }",
        ),
    ] {
        write(
            &root,
            &format!("server/crates/{package}/Cargo.toml"),
            &format!(
                "[package]\nname = '{package}'\nversion = '0.0.0'\nedition = '2024'\n{target}"
            ),
        );
        write(
            &root,
            &format!("server/crates/{package}/src/lib.rs"),
            &format!(
                "#[cfg(not(clippy))]\ncompile_error!(\"host unit must run Clippy\");\n{source}\n"
            ),
        );
    }
    write(
        &root,
        &format!("{CRATE}/build.rs"),
        "fn main() { build_helper::configure(); }\n",
    );
    write(
        &root,
        &format!("{CRATE}/src/lib.rs"),
        "mod consumer;\npub fn entry() { macro_helper::empty!(); }\n",
    );
    check(&root, "entries = []\n", "0 failures", true);
}

#[test]
fn refuses_external_path_package_enabled_only_in_assembled_audit() {
    let external = format!("external-{}", std::process::id());
    let root = fixture(
        "external-dependency",
        "2024",
        &format!(
            "\n[dependencies]\nexternal = {{ path = '../../../../{external}', optional = true }}\n"
        ),
    );
    let manifest = root.join(format!("{CRATE}/Cargo.toml"));
    let source = fs::read_to_string(&manifest).unwrap();
    fs::write(
        manifest,
        source.replacen("assembled-3i = []", "assembled-3i = ['dep:external']", 1),
    )
    .unwrap();
    let external = root.parent().unwrap().join(external);
    write(
        &external,
        "Cargo.toml",
        "[package]\nname = 'external'\nversion = '0.0.0'\nedition = '2024'\n",
    );
    write(
        &external,
        "src/lib.rs",
        "compile_error!(\"external path package must never compile\");\n",
    );
    let source = format!("{CRATE}/src/lib.rs");
    write(
        &root,
        &source,
        "compile_error!(\"member must never compile before the assembled preflight\");\n",
    );
    assert_path_refused(&root, "external");
}

#[test]
fn refuses_excluded_package_that_compiles_member_source() {
    let root = fixture(
        "excluded-package",
        "2024",
        "\nstandalone = []\n[dependencies]\nexcluded = { path = '../excluded' }\n",
    );
    write(
        &root,
        "server/Cargo.toml",
        "[workspace]\nmembers = ['crates/checklist-difftest']\nexclude = ['crates/excluded']\nresolver = '2'\n",
    );
    write(
        &root,
        "server/crates/excluded/Cargo.toml",
        "[package]\nname = 'excluded'\nversion = '0.0.0'\nedition = '2024'\n",
    );
    write(
        &root,
        "server/crates/excluded/src/lib.rs",
        "#[path = \"../../checklist-difftest/src/shared.rs\"]\nmod shared;\npub use shared::entry;\n",
    );
    write(
        &root,
        &format!("{CRATE}/src/lib.rs"),
        "mod consumer;\n#[cfg(feature = \"standalone\")]\nmod shared;\npub fn entry() { excluded::entry(); }\n",
    );
    write(
        &root,
        &format!("{CRATE}/src/shared.rs"),
        "#[expect(unused_variables, reason = \"fixture cap\")]\npub fn entry() { let first = 1; let second = 2; }\n",
    );
    assert_path_refused(&root, "excluded");
}

#[test]
fn refuses_path_packages_for_configured_targets() {
    for target in ["x86_64-apple-darwin", "wasm32-unknown-unknown"] {
        let root = fixture(
            target,
            "2024",
            &format!("\n[target.{target}.dependencies]\nforeign = {{ path = '../foreign' }}\n"),
        );
        write(
            &root,
            "server/Cargo.toml",
            "[workspace]\nmembers = ['crates/checklist-difftest']\nexclude = ['crates/foreign']\nresolver = '2'\n",
        );
        write(
            &root,
            "server/.cargo/config.toml",
            &format!("[build]\ntarget = '{target}'\n"),
        );
        write(
            &root,
            "server/crates/foreign/Cargo.toml",
            "[package]\nname = 'foreign'\nversion = '0.0.0'\nedition = '2024'\n",
        );
        write(
            &root,
            "server/crates/foreign/src/lib.rs",
            "compile_error!(\"foreign package must never compile\");\n",
        );
        assert_path_refused(&root, "foreign");
    }
}

#[test]
fn refuses_missing_and_stale_locks_before_compilation() {
    let root = fixture("invalid-lock", "2024", "");
    write(&root, "quality/baseline.toml", "entries = []\n");
    let missing = audit_locked(&root, &[]);
    let stderr = String::from_utf8(missing.stderr).unwrap();
    assert!(
        !missing.status.success() && stderr.contains("cannot read"),
        "{stderr}"
    );
    assert!(stderr.contains("Cargo.lock"), "{stderr}");
    assert!(!root.join("server/target/debug").exists());

    lock(&root);
    write(
        &root,
        "foreign/Cargo.toml",
        "[package]\nname = 'foreign'\nversion = '0.0.0'\nedition = '2024'\n",
    );
    write(
        &root,
        "foreign/src/lib.rs",
        "compile_error!(\"must never compile\");\n",
    );
    let manifest = root.join(format!("{CRATE}/Cargo.toml"));
    let contents = fs::read_to_string(&manifest).unwrap();
    fs::write(
        manifest,
        format!("{contents}\n[dependencies]\nforeign = {{ path = '../../../foreign' }}\n"),
    )
    .unwrap();
    let stale = audit_locked(&root, &[]);
    let stderr = String::from_utf8(stale.stderr).unwrap();
    assert!(
        !stale.status.success() && stderr.contains("--locked"),
        "{stderr}"
    );
    assert!(!root.join("server/target/debug").exists());
}

#[test]
fn rejects_cfg_gated_breach_cold_after_plain_clippy_and_warm() {
    let manifest = r#"
[lints.rust]
unexpected_cfgs = { level = "warn", check-cfg = ['cfg(checklist_quality_receipt_generation, values(any()))'] }
"#;
    let cold = fixture("recovery-cfg-cold", "2024", manifest);
    let primed = fixture("recovery-cfg-primed", "2024", manifest);
    for root in [&cold, &primed] {
        let source = library().replace(
            "pointer.read() + pointer.read()",
            r#"
    #[cfg(not(checklist_quality_receipt_generation = "1"))]
    { pointer.read() + pointer.read() }
    #[cfg(checklist_quality_receipt_generation = "1")]
    { pointer.read() }"#,
        );
        write(root, &format!("{CRATE}/src/lib.rs"), &source);
    }
    assess(&cold, "src/lib.rs");

    lock(&primed);
    prime(&primed, &[]);
    prime(&primed, &["--features", "checklist-difftest/assembled-3i"]);
    assess(&primed, "src/lib.rs");
    let receipts = primed.join("server/target/checklist-quality-compiler/receipts");
    let original: Vec<_> = fs::read_dir(&receipts)
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(original.len(), 4, "each configuration needs two receipts");

    assess(&primed, "src/lib.rs");
    assert_eq!(fs::read_dir(&receipts).unwrap().count(), original.len());

    fs::write(original[0].path(), "interrupted receipt").unwrap();
    assess(&primed, "src/lib.rs");
    assert!(fs::read_dir(&receipts).unwrap().count() > original.len());
}

#[test]
fn rejects_breach_with_seeded_incomplete_legacy_table_cold_and_warm() {
    let root = fixture("legacy-table", "2024", "");
    write(&root, &format!("{CRATE}/src/lib.rs"), &library());
    let version = Command::new("rustc")
        .arg("-vV")
        .current_dir(root.join("server"))
        .output()
        .unwrap();
    assert!(version.status.success());
    let version = String::from_utf8(version.stdout).unwrap();
    let identity = ["release: ", "commit-hash: ", "host: "]
        .map(|field| {
            version
                .lines()
                .find_map(|line| line.strip_prefix(field))
                .unwrap()
        })
        .join(" ");
    let key =
        Sha256::digest(serde_json::to_vec(&("rustc-default-lints", identity, "2024")).unwrap());
    let mut legacy = String::from("server/target/checklist-quality-lint-cache-v2/");
    for byte in key {
        write!(legacy, "{byte:02x}").unwrap();
    }
    write(&root, &legacy, r#"["dead-code"]"#);

    assess(&root, "src/lib.rs");
    assess(&root, "src/lib.rs");
    assert_eq!(
        fs::read_to_string(root.join(legacy)).unwrap(),
        r#"["dead-code"]"#
    );
}

fn prime(root: &Path, features: &[&str]) {
    let output = cargo(root)
        .args([
            "clippy",
            "--locked",
            "--workspace",
            "--all-targets",
            "--keep-going",
            "--message-format=json",
        ])
        .args(features)
        .args(["--", "-D", "warnings"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let events = String::from_utf8(output.stdout).unwrap();
    let profiles: std::collections::BTreeSet<_> = events
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|event| event["reason"] == "compiler-artifact")
        .map(|event| event["profile"]["test"].as_bool().unwrap())
        .collect();
    assert_eq!(profiles, [false, true].into());
}

fn fixture(name: &str, edition: &str, targets: &str) -> PathBuf {
    let root = Path::new(CHECKER).parent().unwrap().join(format!(
        "checklist-quality-fixtures/{name}-{}",
        std::process::id()
    ));
    for directory in [
        "Packages/ChecklistShared",
        "Sources",
        "Tests",
        "quality/crates.d",
        "quality/moves",
    ] {
        fs::create_dir_all(root.join(directory)).unwrap();
    }
    write(&root, "Package.swift", "");
    write(&root, "Package.resolved", "");
    write(
        &root,
        "apps/macos/Package.swift",
        "let package = Package(targets: [])\n",
    );
    write(
        &root,
        "quality/legacy-swift.sha256",
        "9753b16740c09bbad15e1e251411919de19f31e0315ef5a5c691124a5653774c\n",
    );
    write(&root, "quality/exceptions.toml", "entries = []\n");
    crate_map(&root, "", "");
    write(
        &root,
        "server/Cargo.toml",
        "[workspace]\nmembers = ['crates/checklist-difftest']\nresolver = '2'\n",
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

fn crate_map(root: &Path, additional_rows: &str, edges: &str) {
    write(
        root,
        "docs/server/architecture.md",
        &format!(
            "<!-- quality-crate-map -->\n| Crate | Area | Edges |\n|---|---|---|\n\
             | checklist-difftest | Fixture | {edges} |\n{additional_rows}<!-- /quality-crate-map -->\n"
        ),
    );
}

fn library() -> String {
    format!("mod consumer;\n{UNSAFE_OPERATIONS}").replace("fn main()", "pub fn entry()")
}

fn assess(root: &Path, source: &str) {
    let baseline = format!(
        "entries = [{{rule = '{CAP_RULE}', subject = '{CRATE}/{source}::read_twice', cap = 1}}]\n"
    );
    let message = format!("{CAP_RULE} {CRATE}/{source}: file total 2 exceeds recorded cap 1");
    check(root, &baseline, &message, false);
}

fn check(root: &Path, baseline: &str, message: &str, success: bool) {
    write(root, "quality/baseline.toml", baseline);
    let output = audit(root);
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(output.status.success(), success, "{stdout}\n{stderr}");
    assert!(stdout.contains(message), "{stdout}\n{stderr}");
}

fn assert_path_refused(root: &Path, package: &str) {
    write(root, "quality/baseline.toml", "entries = []\n");
    lock(root);
    let output = audit_locked(root, &[]);
    let stderr = String::from_utf8(output.stderr).unwrap();
    let message = format!("path package {package} 0.0.0 is not a workspace member");
    assert!(!output.status.success(), "{stderr}");
    assert!(stderr.contains(&message), "{stderr}");
    assert!(!root.join("server/target/debug").exists());
}

fn audit(root: &Path) -> std::process::Output {
    lock(root);
    audit_locked(root, &["--clippy-assembled"])
}

fn audit_locked(root: &Path, options: &[&str]) -> std::process::Output {
    Command::new(CHECKER)
        .arg("--root")
        .arg(root)
        .args(["--collect-clippy", "--strict-clippy"])
        .args(options)
        .env("CARGO_TARGET_DIR", root.join("server/target"))
        .env("CARGO_NET_OFFLINE", "true")
        .output()
        .unwrap()
}

fn write(root: &Path, path: &str, source: &str) {
    let file = root.join(path);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, source).unwrap();
}

fn cargo(root: &Path) -> Command {
    let mut cargo = Command::new("cargo");
    cargo
        .current_dir(root.join("server"))
        .env("CARGO_TARGET_DIR", root.join("server/target"))
        .env("CARGO_BUILD_JOBS", "4")
        .env("CARGO_NET_OFFLINE", "true")
        .env("CLIPPY_CONF_DIR", root.join("server"))
        .env("SQLX_OFFLINE", "true")
        .env_remove("RUSTC_WRAPPER")
        .env_remove("RUSTC_WORKSPACE_WRAPPER");
    cargo
}

fn lock(root: &Path) {
    let lockfile = cargo(root)
        .args(["generate-lockfile", "--offline"])
        .output()
        .unwrap();
    assert!(
        lockfile.status.success(),
        "{}",
        String::from_utf8_lossy(&lockfile.stderr)
    );
}

#[test]
fn directory_selected_toolchains_keep_their_own_tables() {
    let root = fixture("toolchains", "2024", "");
    let shared = root.join("shared");
    let individual = root.join("individual");
    fs::write(&shared, []).unwrap();
    fs::write(&individual, []).unwrap();

    for version in ["1.96.0", "1.94.1"] {
        let workspace = root.join(version);
        write(
            &workspace,
            "rust-toolchain.toml",
            &format!("[toolchain]\nchannel = '{version}'\n"),
        );
        let compiler = Command::new("rustup")
            .args(["which", "rustc"])
            .current_dir(&workspace)
            .env_remove("RUSTUP_TOOLCHAIN")
            .output()
            .expect("locate rustup");
        if !compiler.status.success() {
            assert_ne!(
                version, "1.96.0",
                "the pinned workspace toolchain is required"
            );
            eprintln!("install Rust {version} to exercise the two-toolchain regression");
            return;
        }
        let compiler = String::from_utf8(compiler.stdout).unwrap();
        probe_table(&workspace, compiler.trim(), &individual);
        probe_table(&workspace, "rustc", &shared);
    }
    let expected = tables(&individual);
    assert_eq!(expected.len(), 2, "the compiler tables should differ");
    assert_eq!(tables(&shared), expected);
}

fn probe_table(workspace: &Path, compiler: &str, cache: &Path) {
    let output = Command::new(CHECKER)
        .current_dir(workspace)
        .env_remove("RUSTUP_TOOLCHAIN")
        .env_remove("CHECKLIST_QUALITY_CHAINED_WRAPPER")
        .env("CARGO_MANIFEST_DIR", workspace)
        .env(
            "CHECKLIST_QUALITY_PACKAGE_DIRECTORIES",
            serde_json::to_string(&[workspace.canonicalize().unwrap()]).unwrap(),
        )
        .env("CHECKLIST_QUALITY_COMPILER_WRAPPER", "1")
        .env("CHECKLIST_QUALITY_RUN_LINTS", cache)
        .env("CHECKLIST_QUALITY_RECEIPTS", workspace)
        .args([compiler, "--edition=2024", "--print=cfg"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn tables(path: &Path) -> std::collections::BTreeSet<Vec<String>> {
    let tables: std::collections::BTreeMap<String, Vec<String>> =
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    tables.into_values().collect()
}
