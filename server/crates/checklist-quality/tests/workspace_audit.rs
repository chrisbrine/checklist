#[test]
fn repository_passes_quality_audit() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let result = std::process::Command::new(env!("CARGO_BIN_EXE_checklist-quality"))
        .arg("--root")
        .arg(root)
        .arg("--collect-clippy")
        .status()
        .expect("start workspace quality audit");
    assert!(result.success(), "workspace quality audit failed");
}
