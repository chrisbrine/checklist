//! Bounded read-only skill folder hashing and receipt reading (CL-330). The digest is SHA-256
//! over sorted `relative/path NUL sha256 LF` lines, as `scripts/skill_manifest.py` computes it.

use checklist_client_transport::encode_hex;
use ring::digest::{Context, SHA256, digest};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

pub(super) const SKILL_NAME: &str = "checklist";
const RECEIPT_NAME: &str = ".checklist-skill-receipt.json";
const MAX_FILES: usize = 256;
const MAX_BYTES: u64 = 2 * 1024 * 1024;

pub(super) type Files = BTreeMap<String, String>;

/// The skill content that host copies should match.
pub(super) struct Expected {
    pub(super) source: PathBuf,
    pub(super) digest: String,
}

impl Expected {
    pub(super) fn from_source(source: &Path) -> Option<Self> {
        let source = fs::canonicalize(source).ok()?;
        if skill_name(&source).as_deref() != Some(SKILL_NAME) {
            return None;
        }
        let digest = tree_hash(&tree_files(&source).ok()?);
        Some(Self { source, digest })
    }
}

pub(super) fn tree_files(root: &Path) -> Result<Files, String> {
    let mut walk = Walk::default();
    walk_dir(root, root, &mut walk)?;
    Ok(walk.files)
}

/// The files hashed so far and their total size, bounded by the inspection budget.
#[derive(Default)]
struct Walk {
    files: Files,
    bytes: u64,
}

fn walk_dir(root: &Path, dir: &Path, walk: &mut Walk) -> Result<(), String> {
    let entries = fs::read_dir(dir).map_err(|e| format!("cannot read skill folder: {e}"))?;
    let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    for path in paths {
        let meta =
            fs::symlink_metadata(&path).map_err(|e| format!("cannot inspect skill entry: {e}"))?;
        if meta.is_dir() {
            walk_dir(root, &path, walk)?;
        } else if meta.is_file() {
            add_file(root, &path, meta.len(), walk)?;
        } else {
            let error = format!("not a regular file in skill folder: {}", path.display());
            return Err(error);
        }
    }
    Ok(())
}

/// Hash one regular file of `len` bytes unless it is the receipt or `.DS_Store`.
fn add_file(root: &Path, path: &Path, len: u64, walk: &mut Walk) -> Result<(), String> {
    let rel = path.strip_prefix(root).ok().and_then(Path::to_str);
    let rel = rel.ok_or("non-UTF-8 path in skill folder")?;
    let rel = if cfg!(windows) {
        rel.replace('\\', "/")
    } else {
        rel.to_owned()
    };
    if rel == RECEIPT_NAME || path.file_name().is_some_and(|name| name == ".DS_Store") {
        return Ok(());
    }
    walk.bytes = walk.bytes.saturating_add(len);
    if walk.files.len() >= MAX_FILES || walk.bytes > MAX_BYTES {
        return Err("skill folder exceeded inspection budget".into());
    }
    let content = fs::read(path).map_err(|e| format!("cannot read skill file: {e}"))?;
    walk.files
        .insert(rel, encode_hex(digest(&SHA256, &content).as_ref()));
    Ok(())
}

pub(super) fn tree_hash(files: &Files) -> String {
    let mut ctx = Context::new(&SHA256);
    for (rel, sha) in files {
        ctx.update(rel.as_bytes());
        ctx.update(b"\0");
        ctx.update(sha.as_bytes());
        ctx.update(b"\n");
    }
    encode_hex(ctx.finish().as_ref())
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

/// The parsed receipt of a skill folder: `Ok(None)` without one, `Err` when it is unreadable.
pub(super) fn read_receipt(target: &Path) -> Result<Option<Value>, String> {
    let path = target.join(RECEIPT_NAME);
    if fs::symlink_metadata(&path).is_err() {
        return Ok(None);
    }
    let text = fs::read_to_string(&path).map_err(|e| format!("the receipt is unreadable ({e})"))?;
    serde_json::from_str(&text)
        .map(Some)
        .map_err(|e| format!("the receipt is unreadable ({e})"))
}

/// The absolute installer path that a readable receipt records.
pub(super) fn receipt_installer(target: &Path) -> Option<PathBuf> {
    let receipt = read_receipt(target).ok()??;
    let installer = PathBuf::from(receipt.get("installer")?.as_str()?);
    installer.is_absolute().then_some(installer)
}

pub(super) fn parse_file_map(value: Option<&Value>) -> Option<Files> {
    value?
        .as_object()?
        .iter()
        .map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
        .collect()
}
