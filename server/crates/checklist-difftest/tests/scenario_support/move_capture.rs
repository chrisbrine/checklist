use checklist_store_records::importer::{Digest, ImportStorage, digest};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

pub(super) fn import_storage() -> ImportStorage {
    let garage = std::env::var("CHECKLIST_TEST_S3_ADDR").expect("disposable Garage");
    let access = std::env::var("CHECKLIST_7AB_S3_ACCESS").expect("synthetic Garage test access");
    let secret = std::env::var("CHECKLIST_7AB_S3_SECRET").expect("synthetic Garage test secret");
    let bucket = std::env::var("CHECKLIST_7AB_S3_BUCKET").expect("disposable Garage test bucket");
    ImportStorage::connect(
        &format!("http://{garage}"),
        "us-east-1",
        &access,
        &secret,
        None,
        &bucket,
    )
    .unwrap()
}

pub(super) fn generate_projection(root: &Path, case: &str) {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/7Ab/make_projection.py");
    let result = Command::new("python3")
        .arg(fixture)
        .arg(root)
        .arg(case)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "sealed fixture creation failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
}

pub(super) fn export_typed_legacy(root: &Path) -> PathBuf {
    let fence = root.join("fence.json");
    let bundle = root.join("output");
    let result = Command::new(exporter_binary())
        .args(["move", "export", "--capture"])
        .arg(root.join("capture"))
        .arg("--fence")
        .arg(&fence)
        .arg("--fence-sha256")
        .arg(checklist_store_records::importer::hex(&file_digest(&fence)))
        .arg("--output")
        .arg(&bundle)
        .args(["--exporter-build", "7Ab-exportable-fixture"])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "typed synthetic export failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    bundle
}

pub(super) fn exporter_binary() -> PathBuf {
    std::env::var_os("CHECKLIST_5B_SHIM")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::current_exe()
                .unwrap()
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .join("checklist")
        })
}

pub(crate) fn file_digest(path: &Path) -> Digest {
    digest(&fs::read(path).unwrap())
}
