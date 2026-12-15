//! Bounded read-only file walking, deterministic SHA-256 tree digest, and receipt parsing.

use ring::digest::{Context, SHA256, digest};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

pub(super) const SKILL_NAME: &str = "checklist";
pub(super) const RECEIPT_NAME: &str = ".checklist-skill-receipt.json";
const MAX_FILES: usize = 256;
const MAX_BYTES: u64 = 2 * 1024 * 1024;

pub(super) fn tree_files(root: &Path) -> Result<BTreeMap<String, String>, String> {
    let (mut files, mut budget) = (BTreeMap::new(), (0usize, 0u64));
    walk_dir(root, root, &mut files, &mut budget)?;
    Ok(files)
}

fn walk_dir(
    root: &Path,
    dir: &Path,
    files: &mut BTreeMap<String, String>,
    budget: &mut (usize, u64),
) -> Result<(), String> {
    let entries = fs::read_dir(dir).map_err(|e| format!("cannot read skill folder: {e}"))?;
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        walk_entry(root, &path, files, budget)?;
    }
    Ok(())
}

fn walk_entry(
    root: &Path,
    path: &Path,
    files: &mut BTreeMap<String, String>,
    budget: &mut (usize, u64),
) -> Result<(), String> {
    let meta =
        fs::symlink_metadata(path).map_err(|e| format!("cannot inspect skill entry: {e}"))?;
    if meta.file_type().is_symlink() {
        return Err(format!("symbolic link in skill folder: {}", path.display()));
    }
    if meta.is_dir() {
        return walk_dir(root, path, files, budget);
    }
    let rel = relative_posix(root, path)?;
    if rel == RECEIPT_NAME || path.file_name().is_some_and(|n| n == ".DS_Store") {
        return Ok(());
    }
    if !meta.is_file() {
        return Err(format!(
            "not a regular file in skill folder: {}",
            path.display()
        ));
    }
    budget.0 += 1;
    budget.1 = budget.1.saturating_add(meta.len());
    if budget.0 > MAX_FILES || budget.1 > MAX_BYTES {
        return Err("skill folder exceeded inspection budget".into());
    }
    let bytes = fs::read(path).map_err(|e| format!("cannot read skill file: {e}"))?;
    files.insert(rel, hex_lower(digest(&SHA256, &bytes).as_ref()));
    Ok(())
}

fn relative_posix(root: &Path, path: &Path) -> Result<String, String> {
    let rel = path
        .strip_prefix(root)
        .map_err(|_| "invalid relative path")?;
    let parts: Option<Vec<&str>> = rel.iter().map(|c| c.to_str()).collect();
    Ok(parts.ok_or("non-UTF-8 path in skill folder")?.join("/"))
}

pub(super) fn tree_hash(files: &BTreeMap<String, String>) -> String {
    let mut ctx = Context::new(&SHA256);
    for (rel, sha) in files {
        ctx.update(rel.as_bytes());
        ctx.update(b"\0");
        ctx.update(sha.as_bytes());
        ctx.update(b"\n");
    }
    hex_lower(ctx.finish().as_ref())
}

fn hex_lower(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub(super) fn skill_name(folder: &Path) -> Option<String> {
    let text = fs::read_to_string(folder.join("SKILL.md")).ok()?;
    let rest = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))?;
    let end = rest.find("\n---").or_else(|| rest.find("\r\n---"))?;
    rest[..end].lines().find_map(|line| {
        let value = line.strip_prefix("name:")?.trim().trim_matches(['"', '\'']);
        let token = value.split([' ', '\t', '#']).next()?;
        (!token.is_empty()).then(|| token.to_owned())
    })
}

pub(super) fn parse_file_map(value: Option<&Value>) -> Option<BTreeMap<String, String>> {
    value?
        .as_object()?
        .iter()
        .map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
        .collect()
}

pub(super) fn receipt_refs_present(receipt: &Value, files: &BTreeMap<String, String>) -> bool {
    receipt
        .get("linked_references")
        .and_then(Value::as_array)
        .is_none_or(|refs| {
            refs.iter()
                .all(|i| i.as_str().is_some_and(|r| files.contains_key(r)))
        })
}
