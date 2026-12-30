use super::manifest::{LINUX, MAC, WINDOWS};
use anyhow::{Context, Result, ensure};
use flate2::read::GzDecoder;
use std::{
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
};

const MAX: u64 = 512 * 1024 * 1024;

pub fn target() -> Result<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64" | "x86_64") => Ok(MAC),
        ("windows", "x86_64") => Ok(WINDOWS),
        ("linux", "x86_64") => Ok(LINUX),
        _ => anyhow::bail!("unsupported release target"),
    }
}

pub fn program(root: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        root.join("Contents/MacOS/ChecklistApp")
    } else {
        root.to_owned()
    }
}

pub fn desktop(archive: &Path, dest: &Path) -> Result<()> {
    let file = File::open(archive)?;
    #[cfg(windows)]
    {
        let mut zip = zip::ZipArchive::new(file)?;
        ensure!(zip.len() == 1, "unexpected ZIP inventory");
        let mut entry = zip.by_index(0)?;
        ensure!(
            entry.name_raw() == b"checklist-desktop.exe" && entry.unix_mode() == Some(0o100755),
            "invalid ZIP member"
        );
        let size = entry.size();
        extract(&mut entry, dest, size, true)?;
    }
    #[cfg(unix)]
    unpack(file, dest, target()?)?;
    ensure!(program(dest).is_file(), "missing executable");
    Ok(())
}

#[cfg(not(target_os = "macos"))]
pub fn web(archive: &Path, dest: &Path) -> Result<String> {
    let pin = unpack(File::open(archive)?, dest, "web")?.context("missing web manifest")?;
    Ok(crate::assets::Assets::load(dest, Some(&pin))?.digest)
}

fn member(dest: &Path, kind: &str, name: &str) -> Result<(PathBuf, bool)> {
    ensure!(
        name.len() <= 1024
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_@+./ -".contains(&b)),
        "invalid filename"
    );
    ensure!(
        name.split('/').all(|part| !matches!(part, "" | "." | "..")),
        "unsafe archive path"
    );
    match kind {
        LINUX => {
            ensure!(name == "checklist-desktop", "unexpected Linux member");
            Ok((dest.to_owned(), true))
        }
        MAC => {
            let relative = name
                .strip_prefix("Checklist.app/Contents/")
                .context("unexpected app member")?;
            let path = dest.join("Contents").join(relative);
            fs::create_dir_all(path.parent().context("missing app directory")?)?;
            Ok((
                path,
                matches!(relative, "MacOS/ChecklistApp" | "MacOS/checklist"),
            ))
        }
        "web" => {
            ensure!(
                !name.contains('/') && name != "asset-manifest.json",
                "unexpected web member"
            );
            let name = if name == "manifest.json" {
                "asset-manifest.json"
            } else {
                name
            };
            Ok((dest.join(name), false))
        }
        _ => anyhow::bail!("unsupported archive"),
    }
}

fn unpack(input: File, dest: &Path, kind: &str) -> Result<Option<String>> {
    let mut archive = tar::Archive::new(GzDecoder::new(input).take(2 * MAX + 1));
    let mut remaining = 2 * MAX;
    let mut pin = None;
    for (index, entry) in archive.entries()?.enumerate() {
        let mut entry = entry?;
        ensure!(
            index < 2048 && entry.header().entry_type().is_file(),
            "unexpected tar member"
        );
        let size = entry.size();
        remaining = remaining.checked_sub(size).context("oversized archive")?;
        let (path, executable) = member(dest, kind, std::str::from_utf8(&entry.path_bytes())?)?;
        if kind == "web" && path.ends_with("asset-manifest.json") {
            // Bind the launcher pin to bytes in the authenticated archive, never
            // to a later reread of an untrusted installation directory.
            pin = Some(write_manifest(&mut entry, &path, size)?);
        } else {
            extract(&mut entry, &path, size, executable)?;
        }
    }
    Ok(pin)
}

fn write_manifest(entry: &mut impl Read, path: &Path, size: u64) -> Result<String> {
    ensure!(size <= 1024 * 1024, "oversized asset manifest");
    let mut data = Vec::new();
    entry.take(size + 1).read_to_end(&mut data)?;
    extract(&mut data.as_slice(), path, size, false)?;
    Ok(checklist_domain::identity::Digest::hash(&data).to_string())
}

fn extract(source: &mut impl Read, dest: &Path, size: u64, executable: bool) -> Result<()> {
    ensure!(size <= MAX && (!executable || size > 0), "bad member size");
    let mut out = File::create_new(dest)?;
    ensure!(
        io::copy(&mut source.take(size + 1), &mut out)? == size,
        "archive size mismatch"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        out.set_permissions(fs::Permissions::from_mode(if executable {
            0o755
        } else {
            0o644
        }))?;
    }
    out.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_unsafe_members() {
        let dir = Path::new("unused");
        for bad in [
            "../data",
            "/bad",
            "a\\b",
            "a:b",
            "./a",
            "dir/a",
            "asset-manifest.json",
        ] {
            assert!(member(dir, "web", bad).is_err());
        }
        assert!(member(dir, MAC, "Checklist.app/Contents/../foo").is_err());
        assert!(member(dir, LINUX, "checklist").is_err());
        assert_eq!(
            member(dir, "web", "manifest.json").unwrap().0,
            dir.join("asset-manifest.json")
        );
    }
}
