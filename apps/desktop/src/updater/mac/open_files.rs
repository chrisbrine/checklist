//! Match open_file_records in script/retire_old_bundles.py. Filtering by
//! directory in lsof itself would discard unread mappings with no pathname.
use super::{Inventory, processes::resolve};
use anyhow::{Context, Result, ensure};
use std::{collections::HashSet, path::Path, process::Command};

pub(super) fn check(work: &Path, entries: &Inventory) -> Result<()> {
    // SAFETY: getuid has no arguments or memory preconditions.
    let uid = unsafe { libc::getuid() };
    let output = Command::new("/usr/sbin/lsof")
        .args(["-nP", "-a", "-u", &uid.to_string(), "-F0pfDin"])
        .output()?;
    ensure!(output.status.success(), "incomplete lsof inspection");
    let canonical = work.canonicalize()?;
    let device = entries.get(work).context("missing transaction root")?.0 as u32;
    warnings(&output.stderr, &[work, &canonical], device)?;
    #[cfg(test)]
    {
        // Supplement the real inspection with an isolated 4.91 diagnostic.
        let fixture = work.with_file_name("recovery-fixtures").join("lsof");
        if fixture.try_exists()? {
            complete(&std::fs::read(fixture)?)?;
        }
    }
    complete(&output.stdout)?;
    let targets = entries.values().map(|e| (e.0, e.1)).collect();
    inspect(&output.stdout, &canonical, &targets)
}

fn unread(name: &str) -> bool {
    if name.starts_with("vnode: ") {
        return !matches!(name, "vnode: FD unavailable" | "vnode: process unavailable");
    }
    name == "no more information"
        || name.split_once(" info error: ").is_some_and(|(kind, _)| {
            matches!(kind, "cwd|rtd" | "FD" | "FILEPORT" | "region" | "thread")
        })
}

fn complete(bytes: &[u8]) -> Result<()> {
    ensure!(
        bytes.starts_with(b"p") && bytes.ends_with(b"\0\n"),
        "incomplete lsof output"
    );
    for field in bytes.split(|b| matches!(b, 0 | b'\n')) {
        if let Some(name) = field.strip_prefix(b"n") {
            ensure!(
                !unread(&String::from_utf8_lossy(name)),
                "unread lsof record"
            );
        }
    }
    Ok(())
}

fn ambiguous(c: char) -> bool {
    !(' '..='~').contains(&c) || matches!(c, '\\' | '^' | '?')
}

// Only the complete, known warning for an unrelated SMB mount is harmless.
fn warnings(bytes: &[u8], roots: &[&Path], device: u32) -> Result<()> {
    let mut lines = std::str::from_utf8(bytes)?.split_inclusive('\n');
    while let Some(first) = lines.next() {
        let mount = first
            .strip_prefix("lsof: WARNING: can't stat() smbfs file system ")
            .and_then(|s| s.strip_suffix('\n'))
            .context("unexpected lsof warning")?;
        ensure!(
            mount.starts_with('/') && !mount.contains(ambiguous),
            "ambiguous mount"
        );
        ensure!(
            lines.next() == Some("      Output information may be incomplete.\n"),
            "unknown mount warning"
        );
        let hex = lines
            .next()
            .and_then(|s| s.strip_prefix("      assuming \"dev="))
            .and_then(|s| s.strip_suffix("\" from mount table\n"))
            .context("unknown mount device")?;
        ensure!(
            hex.len() <= 8
                && hex
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
            "invalid device"
        );
        ensure!(
            u32::from_str_radix(hex, 16)? != device,
            "unread transaction volume"
        );
        let mount = mount.to_lowercase();
        for root in roots {
            let root = root.to_str().context("invalid root")?.to_lowercase();
            ensure!(
                !Path::new(&root).starts_with(&mount) && !Path::new(&mount).starts_with(&root),
                "unread transaction mount"
            );
        }
    }
    Ok(())
}

#[derive(Default)]
struct FileRecord<'a> {
    device: Option<u64>,
    inode: Option<u64>,
    names: Vec<&'a str>,
}

impl<'a> FileRecord<'a> {
    fn finish(
        &mut self,
        targets: &HashSet<(u64, u64)>,
        paths: &mut HashSet<&'a str>,
        root: &Path,
    ) -> Result<()> {
        let id = self.device.take().zip(self.inode.take());
        if let Some(key) = id {
            ensure!(!targets.contains(&key), "open transaction identity");
        }
        for name in self.names.drain(..) {
            if id.is_none()
                && let Some(at) = name.find(ambiguous)
            {
                check_prefix(&name[..at], root)?;
            }
            paths.insert(name);
        }
        Ok(())
    }
}

fn check_prefix(hint: &str, root: &Path) -> Result<()> {
    let (parent, fragment) = hint.rsplit_once('/').context("missing path prefix")?;
    let parent = resolve(Path::new(if parent.is_empty() { "/" } else { parent }))?;
    let prefix = format!(
        "{}/{}",
        parent.display().to_string().trim_end_matches('/'),
        fragment
    )
    .to_lowercase();
    let root = root.to_str().context("invalid root")?.to_lowercase();
    ensure!(
        !root.starts_with(&prefix) && !prefix.starts_with(&format!("{root}/")),
        "ambiguous transaction path"
    );
    Ok(())
}

fn inspect(bytes: &[u8], root: &Path, targets: &HashSet<(u64, u64)>) -> Result<()> {
    let mut paths = HashSet::new();
    let mut record = FileRecord::default();
    let text = String::from_utf8_lossy(bytes);
    for field in text.split('\0') {
        let field = field.strip_prefix('\n').unwrap_or(field);
        let Some((tag, value)) = field.split_at_checked(1) else {
            continue;
        };
        match tag {
            "p" | "f" => record.finish(targets, &mut paths, root)?,
            "D" => {
                record.device = value.strip_prefix("0x").map_or_else(
                    || value.parse().ok(),
                    |hex| u64::from_str_radix(hex, 16).ok(),
                )
            }
            "i" => record.inode = value.parse().ok().filter(|n| *n > 0),
            "n" if value.starts_with('/') => record.names.push(value),
            _ => (),
        }
    }
    record.finish(targets, &mut paths, root)?;
    for name in paths {
        ensure!(
            !resolve(Path::new(name))?.starts_with(root),
            "open transaction path"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unread_names_and_ordinary_disappearing_files() {
        let scan = |name: &str| complete(format!("p4242\0\nf3\0n{name}\0\n").as_bytes());
        for name in [
            "region info error: Operation timed out",
            "cwd|rtd info error: Operation not permitted",
            "thread info error: Operation not permitted",
            "FD info error: Operation not permitted",
            "FILEPORT info error: Operation not permitted",
            "no more information",
            "vnode: Input/output error",
        ] {
            assert!(scan(name).is_err(), "{name}");
        }
        for name in [
            "vnode: FD unavailable",
            "vnode: process unavailable",
            "(revoked)",
            "unknown file type: 12",
            "/private/tmp/region info error: a file",
            "->0xa6c6f33b4305dc30",
        ] {
            scan(name).unwrap();
        }
        assert!(complete(b"").is_err());
        assert!(complete(b"p4242\0\nf3\0n/truncated").is_err());
    }

    #[test]
    fn identities_and_ambiguous_names_protect_renamed_entries() {
        let root = Path::new("/work/transaction");
        let ids = HashSet::from([(42, 101)]);
        assert!(inspect(b"p1\0\nf3\0D0x2a\0i101\0n/elsewhere\0\n", root, &ids).is_err());
        assert!(inspect(b"p1\0\nf3\0n/work/trans?ction\0\n", root, &ids).is_err());
        inspect(b"p1\0\nf3\0D42\0i102\0n/elsewhere\0\n", root, &ids).unwrap();
    }

    #[test]
    fn only_unrelated_smb_warnings_are_allowed() {
        let roots = [Path::new("/work/transaction")];
        let warning = |mount: &str| {
            format!(
                "lsof: WARNING: can't stat() smbfs file system {mount}\n      Output information may be incomplete.\n      assuming \"dev=2a\" from mount table\n"
            )
        };
        let unrelated = warning("/Volumes/Backup");
        warnings(unrelated.as_bytes(), &roots, 1).unwrap();
        assert!(warnings(unrelated.as_bytes(), &roots, 42).is_err());
        for mount in ["/WORK", "/work/transaction/mnt", "/Volumes/ambiguous?"] {
            assert!(warnings(warning(mount).as_bytes(), &roots, 1).is_err());
        }
        assert!(warnings(format!("{unrelated}unknown\n").as_bytes(), &roots, 1).is_err());
    }
}
