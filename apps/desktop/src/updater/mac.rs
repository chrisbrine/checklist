use super::archive::program;
use anyhow::{Context, Result, ensure};
use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::Command,
};

const REQUIREMENT: &str = concat!(
    "anchor apple generic",
    " and certificate 1[field.1.2.840.113635.100.6.2.6] exists",
    " and certificate leaf[field.1.2.840.113635.100.6.1.13] exists",
    " and certificate leaf[subject.OU] = \"M97PTQ2G59\""
);

pub fn validate(bundle: &Path) -> Result<()> {
    let cli = bundle.join("Contents/MacOS/checklist");
    signature(bundle, "org.checklist.app")?;
    signature(&cli, "org.checklist.app.cli")?;
    for binary in [program(bundle), cli] {
        let meta = binary.symlink_metadata()?;
        ensure!(
            meta.is_file() && meta.mode() & 0o111 == 0o111,
            "missing executable"
        );
        let universal = Command::new("/usr/bin/lipo")
            .arg("-archs")
            .arg(&binary)
            .output()?;
        let archs = std::str::from_utf8(&universal.stdout)?.trim();
        ensure!(
            universal.status.success() && matches!(archs, "arm64 x86_64" | "x86_64 arm64"),
            "expected universal binaries"
        );
    }
    Ok(())
}

fn signature(bundle: &Path, id: &str) -> Result<()> {
    let requirement = format!("=identifier \"{id}\" and {REQUIREMENT}");
    let result = Command::new("/usr/bin/codesign")
        .args([
            "--verify",
            "--deep",
            "--strict",
            "--all-architectures",
            "-R",
            &requirement,
        ])
        .arg(bundle)
        .output()?;
    ensure!(
        result.status.success(),
        "Apple signature, team or bundle ID mismatch"
    );
    Ok(())
}

pub fn distribution(bundle: &Path) -> Result<()> {
    let result = Command::new("/usr/bin/plutil")
        .args(["-convert", "json", "-o", "-"])
        .arg(bundle.join("Contents/Info.plist"))
        .output()?;
    ensure!(result.status.success(), "invalid app property list");
    let info: serde_json::Value = serde_json::from_slice(&result.stdout)?;
    ensure!(
        info["CFBundleExecutable"] == "ChecklistApp",
        "wrong app executable"
    );
    for key in [
        "ChecklistMachineApprovalPermits",
        "ChecklistMachineRevocationPermits",
        "ChecklistMachineHostPermits",
        "ChecklistComputerRenamePermits",
        "ChecklistMachineGrantPermits",
    ] {
        ensure!(info.get(key).is_none(), "unexpected installation permits");
    }
    Ok(())
}

type Inventory = BTreeMap<PathBuf, (u64, u64, u64, i64, i64)>;

fn inventory(root: &Path, entries: &mut Inventory) -> Result<()> {
    let meta = root.symlink_metadata()?;
    ensure!(meta.is_file() || meta.is_dir(), "unsafe bundle entry");
    let name = root
        .file_name()
        .context("missing entry name")?
        .to_string_lossy()
        .to_ascii_lowercase();
    ensure!(
        !matches!(name.as_str(), ".git" | ".checklist-workspace.json")
            && !name.contains("trash-stage"),
        "protected bundle entry"
    );
    entries.insert(
        root.to_owned(),
        (
            meta.dev(),
            meta.ino(),
            meta.size(),
            meta.ctime(),
            meta.ctime_nsec(),
        ),
    );
    if meta.is_dir() {
        for item in fs::read_dir(root)? {
            inventory(&item?.path(), entries)?;
        }
    }
    Ok(())
}

// Only the exact prior bundle exchanged into this transaction can be retired.
// Never sweep sibling app bundles or concurrent incoming installations.
pub fn guard_retirement(work: &Path) -> Result<()> {
    let app = work.join("Checklist.app");
    if !app.try_exists()? {
        return Ok(());
    }
    for parent in work.ancestors() {
        ensure!(
            !parent.join(".checklist-workspace.json").try_exists()?,
            "protected workspace"
        );
    }
    let mut before = Inventory::new();
    inventory(&app, &mut before)?;
    let open = Command::new("/usr/sbin/lsof")
        .args(["-nP", "-F", "p", "+D"])
        .arg(&app)
        .output()?;
    ensure!(
        open.status.code() == Some(1) && open.stdout.is_empty() && open.stderr.is_empty(),
        "bundle may be in use"
    );
    let mut after = Inventory::new();
    inventory(&app, &mut after)?;
    ensure!(before == after, "bundle changed during retirement");
    Ok(())
}
