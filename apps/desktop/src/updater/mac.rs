mod processes;
mod recovery;

use super::archive::program;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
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

// A basename can be reused before a deferred retirement runs. Bind both
// directories to the volume, file number and creation instant at staging.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Identity {
    device: u64,
    inode: u64,
    created: std::time::SystemTime,
}

fn identity(path: &Path) -> Result<Identity> {
    let meta = path.symlink_metadata()?;
    ensure!(meta.is_dir(), "expected a real directory");
    Ok(Identity {
        device: meta.dev(),
        inode: meta.ino(),
        created: meta.created()?,
    })
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct Targets {
    work: Identity,
    previous: Identity,
    candidate: Identity,
}

impl Targets {
    pub fn create(tx: &super::storage::Transaction) -> Result<Self> {
        use std::os::unix::fs::DirBuilderExt;
        let previous = identity(&tx.installed)?;
        fs::DirBuilder::new().mode(0o700).create(tx.work())?;
        fs::create_dir(tx.staged())?;
        Ok(Self {
            work: identity(&tx.work())?,
            previous,
            candidate: identity(&tx.staged())?,
        })
    }

    pub fn check_swap(&self, tx: &super::storage::Transaction, forward: bool) -> Result<()> {
        self.retiring(!forward).verify(&tx.work())?;
        let installed = if forward {
            self.previous
        } else {
            self.candidate
        };
        ensure!(
            identity(&tx.installed)? == installed,
            "installation replaced"
        );
        Ok(())
    }

    pub fn retiring(&self, success: bool) -> Retired {
        Retired {
            work: self.work,
            bundle: if success {
                self.previous
            } else {
                self.candidate
            },
        }
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct Retired {
    work: Identity,
    bundle: Identity,
}

impl Retired {
    fn verify(&self, path: &Path) -> Result<()> {
        ensure!(
            identity(path)? == self.work,
            "transaction directory replaced"
        );
        ensure!(
            identity(&path.join("Checklist.app"))? == self.bundle,
            "retired app replaced"
        );
        Ok(())
    }
}

fn nonce(text: &str) -> bool {
    text.len() == 32
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

// Match is_trash_stage and SCRATCH_STAGE_NAME in script/retire_old_bundles.py.
// A staged Trash item may retain an extension, including additional dots.
fn trash_stage(name: &str) -> bool {
    // Two possible markers can share a hyphen. Test each possible start.
    name.match_indices('-').any(|(at, _)| {
        name[at..]
            .strip_prefix("-.checklist-trash-")
            .is_some_and(|tail| nonce(tail.split('.').next().unwrap_or_default()))
    })
}

fn interrupted(name: &str) -> bool {
    trash_stage(name) || scratch_stage(name)
}

fn scratch_stage(name: &str) -> bool {
    name.starts_with('.')
        && name
            .rsplit_once(".checklist-retiring-")
            .is_some_and(|(_, id)| nonce(id))
}

// Python casefold() against these two ASCII markers. These are the only
// non-ASCII scalars whose full folds occur in either name (s, k, st).
// Compatibility normalization would also match names the script permits.
fn protected_marker(name: &str) -> bool {
    let folded = name
        .replace('ſ', "s")
        .replace('K', "k")
        .replace(['ﬅ', 'ﬆ'], "st");
    folded.eq_ignore_ascii_case(".git") || folded.eq_ignore_ascii_case(".checklist-workspace.json")
}

type Inventory = BTreeMap<PathBuf, (u64, u64, u32, u64, i64, i64, std::time::SystemTime)>;

fn inventory(root: &Path, entries: &mut Inventory) -> Result<()> {
    let meta = root.symlink_metadata()?;
    ensure!(meta.is_file() || meta.is_dir(), "unsafe transaction entry");
    let name = root
        .file_name()
        .and_then(|v| v.to_str())
        .context("invalid entry name")?;
    ensure!(
        !protected_marker(name) && !interrupted(name),
        "protected transaction entry"
    );
    entries.insert(
        root.to_owned(),
        (
            meta.dev(),
            meta.ino(),
            meta.mode(),
            meta.size(),
            meta.ctime(),
            meta.ctime_nsec(),
            meta.created()?,
        ),
    );
    if meta.is_dir() {
        for item in fs::read_dir(root)? {
            inventory(&item?.path(), entries)?;
        }
    }
    Ok(())
}

fn snapshot(work: &Path, expected: &Retired) -> Result<Inventory> {
    expected.verify(work)?;
    for parent in work.ancestors().skip(1) {
        match parent.join(".checklist-workspace.json").symlink_metadata() {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            _ => anyhow::bail!("protected workspace"),
        }
    }
    let mut entries = Inventory::new();
    inventory(work, &mut entries)?;
    recovery::check(work, &entries)?;
    expected.verify(work)?;
    Ok(entries)
}

pub fn retire(item: &super::storage::Retirement) -> Result<()> {
    use trash::macos::{DeleteMethod, TrashContextExtMacos};
    let work = &item.work;
    let expected = item
        .targets
        .as_ref()
        .context("unverified retirement identities")?;
    let before = snapshot(work, expected)?;
    processes::check(work)?;
    let open = Command::new("/usr/sbin/lsof")
        .args(["-nP", "-F", "p", "+D"])
        .arg(work)
        .output()?;
    ensure!(
        open.status.code() == Some(1) && open.stdout.is_empty() && open.stderr.is_empty(),
        "transaction may be in use"
    );
    ensure!(
        before == snapshot(work, expected)?,
        "transaction changed during retirement"
    );
    let mut context = trash::TrashContext::default();
    context.set_delete_method(DeleteMethod::NsFileManager);
    context.delete(work)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{interrupted, protected_marker};

    #[test]
    fn python_casefold_marker_equivalents() {
        for name in [
            ".GiT",
            ".checklist-workſpace.json",
            ".CHECKLIſT-WORKSPACE.JſON",
            ".checkliﬅ-workspace.json",
            ".checkliﬆ-workſpace.json",
        ] {
            assert!(protected_marker(name), "{name}");
        }
        for name in [
            ".gİt",
            ".gi\u{307}t",
            ".ｇit",
            ".checklist-workßpace.json",
            ".checkliﬀ-workspace.json",
            ".checkliﬁ-workspace.json",
            ".checkliﬂ-workspace.json",
            ".checkliﬃ-workspace.json",
            ".checkliﬄ-workspace.json",
            ".git.bak",
        ] {
            assert!(!protected_marker(name), "{name}");
        }
        let id = "0123456789abcdef0123456789abcdef";
        assert!(!interrupted(&format!("saved-.checkliſt-trash-{id}.app")));
        assert!(!interrupted(&format!(".checkliﬆ-retiring-{id}")));
    }
}
