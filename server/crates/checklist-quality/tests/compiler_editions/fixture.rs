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

pub(super) fn crate_map(root: &Path, additional_rows: &str, edges: &str) {
    write(
        root,
        "docs/server/architecture.md",
        &format!(
            "<!-- quality-crate-map -->\n| Crate | Area | Edges |\n|---|---|---|\n\
             | checklist-difftest | Fixture | {edges} |\n{additional_rows}<!-- /quality-crate-map -->\n"
        ),
    );
}

pub(super) fn write(root: &Path, path: &str, source: &str) {
    let file = root.join(path);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, source).unwrap();
}
