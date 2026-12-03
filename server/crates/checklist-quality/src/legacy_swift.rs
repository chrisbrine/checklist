use sha2::{Digest, Sha256};
use std::fmt::Write;
use std::fs;
use std::path::{Path, PathBuf};

use crate::Result;

pub(crate) fn check(root: &Path) -> Result<()> {
    let expected = fs::read_to_string(root.join("quality/legacy-swift.sha256"))?;
    if fingerprint(root)? != expected.trim() {
        return Err("legacy root Swift package differs from quality/legacy-swift.sha256".into());
    }
    Ok(())
}

pub(crate) fn fingerprint(root: &Path) -> Result<String> {
    let mut paths = vec![
        PathBuf::from("Package.swift"),
        PathBuf::from("Package.resolved"),
    ];
    for name in ["Sources", "Tests", "Packages/ChecklistShared"] {
        input_files(root, Path::new(name), &mut paths)?;
    }
    paths.sort();
    let mut hash = Sha256::new();
    for path in paths {
        let name = path.to_str().ok_or("non-UTF-8 legacy Swift path")?;
        hash.update((name.len() as u64).to_be_bytes());
        hash.update(name);
        hash.update(Sha256::digest(fs::read(root.join(path))?));
    }
    let mut hex = String::with_capacity(64);
    for byte in hash.finalize() {
        write!(hex, "{byte:02x}")?;
    }
    Ok(hex)
}

fn input_files(root: &Path, directory: &Path, paths: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(root.join(directory))? {
        let entry = entry?;
        let name = entry.file_name();
        if name.to_str().is_some_and(|name| name.starts_with('.')) {
            continue;
        }
        let path = directory.join(name);
        let kind = entry.file_type()?;
        if kind.is_dir() {
            input_files(root, &path, paths)?;
        } else if kind.is_file() {
            paths.push(path);
        } else {
            return Err(format!("unsupported legacy Swift input: {}", path.display()).into());
        }
    }
    Ok(())
}
