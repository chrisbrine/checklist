use super::{
    git::Git,
    paths::{Leaf, Observation, open_root, refused, relative},
};
use checklist_client::commands::BrokerBinding;
use ring::digest::{Context, SHA256, digest};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs::{File, OpenOptions},
    io::{self, Read, Seek, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

const MAX_FILES: usize = 20_000;
const MAX_BYTES: u64 = 500 * 1024 * 1024;
const MAX_LINKS: usize = 32;
const MAGIC: &[u8] = b"checklist-source/1\n";

pub struct BoundWorkspace {
    path: PathBuf,
    descriptor: File,
    pin: (u64, u64),
}

impl BoundWorkspace {
    /// Call in the trusted host after 6A verifies the process and channel and
    /// obtains the canonical workspace from the provider's launch observation.
    pub fn from_observed_root(path: &Path, binding: &BrokerBinding) -> io::Result<Self> {
        binding.validate().map_err(|_| refused("ROOT_MISMATCH"))?;
        if !matches!(
            (binding.provider.as_str(), binding.binding_scope.as_str()),
            ("codex", "codex_cli") | ("claude", "claude_cli")
        ) {
            return Err(refused("ROOT_MISMATCH"));
        }
        let descriptor = open_root(path)?;
        let pin = identity(&descriptor)?;
        let tuple = (
            "checklist-cli-workspace-v1",
            &binding.root_ref,
            pin.0.to_string(),
            pin.1.to_string(),
        );
        if sha(&serde_jcs::to_vec(&tuple).map_err(io::Error::other)?)
            != binding.root_fingerprint.to_string()
        {
            return Err(refused("ROOT_MISMATCH"));
        }
        Ok(Self {
            path: path.into(),
            descriptor,
            pin,
        })
    }

    pub(crate) fn verify(&self) -> io::Result<()> {
        if identity(&open_root(&self.path)?)? != self.pin {
            return Err(refused("ROOT_MISMATCH"));
        }
        Ok(())
    }
}

/// Capture into an unnamed file that is released when its last descriptor closes.
/// The upload starts at offset zero and uses the returned length and digest.
pub fn stage(
    workspace: &BoundWorkspace,
    additional_paths: &[String],
    verify_conversation: impl Fn() -> io::Result<()>,
) -> io::Result<(File, CapturedSource)> {
    let mut archive = OpenOptions::new()
        .read(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_TMPFILE | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open("/tmp")?;
    let metadata = capture(
        workspace,
        additional_paths,
        &mut archive,
        verify_conversation,
    )?;
    archive.rewind()?;
    Ok((archive, metadata))
}

fn identity(directory: &File) -> io::Result<(u64, u64)> {
    let observation = Observation::from(&directory.metadata()?);
    Ok((observation.device, observation.inode))
}

/// Object proof and signed metadata. The upload must use this exact length and
/// SHA-256 and the broker must discard the stage on any error.
#[derive(Serialize)]
pub struct CapturedSource {
    pub bytes: u64,
    pub archive_sha256: String,
    pub sha256: String,
    pub base_revision: Option<String>,
    pub index_sha256: String,
    pub git_path: String,
    pub git_version: String,
    pub instruction_refs: Vec<Value>,
}

#[derive(PartialEq, Serialize)]
struct Catalog {
    base_revision: Option<String>,
    index_sha256: String,
    additional_paths: Vec<String>,
    files: BTreeMap<String, Entry>,
}

#[derive(PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Entry {
    File {
        offset: u64,
        size: u64,
        executable: bool,
        sha256: String,
    },
    Deleted,
    Symlink {
        target: String,
        sha256: String,
    },
}

/// Write the archive to an empty, private staging file chosen by the broker.
/// The callback rechecks the same kernel-backed conversation observation
/// before any file is opened and again before the broker uses the result.
pub fn capture(
    workspace: &BoundWorkspace,
    additional_paths: &[String],
    destination: impl Write,
    verify_conversation: impl Fn() -> io::Result<()>,
) -> io::Result<CapturedSource> {
    if additional_paths.len() > MAX_FILES {
        return Err(refused("SOURCE_LIMIT_EXCEEDED"));
    }
    for path in additional_paths {
        relative(path)?;
    }
    verify_conversation()?;
    workspace.verify()?;
    let git = Git::select()?;
    let root = &workspace.descriptor;
    let version = git.run(root, &["--version"])?;
    let git_version = std::str::from_utf8(&version)
        .ok()
        .map(str::trim_end)
        .filter(|version| version.starts_with("git version ") && version.len() <= 120)
        .ok_or_else(|| refused("SOURCE_GIT_FAILED"))?
        .to_owned();

    let mut archive = ArchiveWriter {
        destination,
        hash: Some(Context::new(&SHA256)),
        bytes: 0,
    };
    archive.write_all(MAGIC)?;
    let catalog = scan(root, &git, additional_paths, &mut archive)?;
    let instruction_refs = instructions(&catalog.files)?;
    let encoded = serde_jcs::to_vec(&catalog).map_err(io::Error::other)?;
    archive.write_all(&encoded)?;
    archive.write_all(&(encoded.len() as u64).to_be_bytes())?;
    archive.flush()?;

    let mut replay = replay_writer();
    if scan(root, &git, additional_paths, &mut replay)? != catalog {
        return Err(refused("SOURCE_CHANGED"));
    }
    workspace.verify()?;
    verify_conversation()?;

    Ok(CapturedSource {
        bytes: archive.bytes,
        archive_sha256: hex(archive
            .hash
            .expect("archive has a digest")
            .finish()
            .as_ref()),
        sha256: sha(&encoded),
        base_revision: catalog.base_revision,
        index_sha256: catalog.index_sha256,
        git_path: git
            .path()
            .to_str()
            .ok_or_else(|| refused("SOURCE_GIT_UNTRUSTED"))?
            .to_owned(),
        git_version,
        instruction_refs,
    })
}

fn scan(
    root: &File,
    git: &Git,
    additional: &[String],
    destination: &mut ArchiveWriter<impl Write>,
) -> io::Result<Catalog> {
    let index_sha256 = git_boundary(root, git)?;
    let base_revision = git.head(root)?;
    let mut paths = BTreeMap::new();
    if let Some(base) = &base_revision {
        let tree = git.run(root, &["ls-tree", "-rz", base])?;
        tracked(&mut paths, &tree, false)?;
    }
    let index = git.run(root, &["ls-files", "--stage", "-z"])?;
    tracked(&mut paths, &index, true)?;
    let untracked = git.run(root, &["ls-files", "--others", "--exclude-standard", "-z"])?;
    for path in records(&untracked)? {
        paths.insert(path, false);
    }
    let mut additional_paths = BTreeSet::new();
    for path in additional {
        paths.insert(path.clone(), false);
        additional_paths.insert(path.clone());
    }
    if paths.len() > MAX_FILES {
        return Err(refused("SOURCE_LIMIT_EXCEEDED"));
    }
    let files = paths
        .into_iter()
        .map(|(path, may_be_deleted)| {
            let entry = capture_entry(root, &path, may_be_deleted, destination)?;
            Ok((path, entry))
        })
        .collect::<io::Result<BTreeMap<_, _>>>()?;
    Ok(Catalog {
        base_revision,
        index_sha256,
        additional_paths: additional_paths.into_iter().collect(),
        files,
    })
}

fn git_boundary(root: &File, git: &Git) -> io::Result<String> {
    // Explicit .git directory only. Reject indirections before any inventory.
    for forbidden in [
        ".git/commondir",
        ".git/objects/info/alternates",
        ".git/objects/info/http-alternates",
    ] {
        match Leaf::at(root, forbidden).and_then(|leaf| leaf.stat()) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            _ => return Err(refused("SOURCE_PATH_OUTSIDE_SCOPE")),
        }
    }
    for metadata in [".git/HEAD", ".git/config", ".git/info/exclude"] {
        match Leaf::at(root, metadata).and_then(|leaf| leaf.stat()) {
            Ok(stat) if stat.kind() == libc::S_IFREG && stat.links == 1 => {}
            Err(error)
                if metadata == ".git/info/exclude" && error.kind() == io::ErrorKind::NotFound => {}
            _ => return Err(refused("SOURCE_PATH_OUTSIDE_SCOPE")),
        }
    }
    let configs = git.run(
        root,
        &[
            "config",
            "--local",
            "--no-includes",
            "--null",
            "--name-only",
            "--list",
        ],
    )?;
    if configs.split(|byte| *byte == 0).any(|key| {
        key.starts_with(b"include.")
            || key.starts_with(b"includeif.")
            || (key.starts_with(b"remote.")
                && (key.ends_with(b".promisor") || key.ends_with(b".partialclonefilter")))
            || matches!(
                key,
                b"core.worktree"
                    | b"core.excludesfile"
                    | b"core.attributesfile"
                    | b"core.splitindex"
            )
    }) {
        return Err(refused("SOURCE_GIT_CONFIGURATION_OUTSIDE_SCOPE"));
    }
    let index = Leaf::at(root, ".git/index")?;
    match index.stat() {
        Ok(stat) if stat.kind() == libc::S_IFREG && stat.links == 1 => {
            if stat.size > 24 * 1024 * 1024 {
                return Err(refused("SOURCE_LIMIT_EXCEEDED"));
            }
            hash_file(&index, &stat, io::sink())
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(sha(&[])),
        _ => Err(refused("SOURCE_PATH_OUTSIDE_SCOPE")),
    }
}

fn records(output: &[u8]) -> io::Result<impl Iterator<Item = String>> {
    if !output.is_empty() && output.last() != Some(&0) {
        return Err(refused("SOURCE_GIT_FAILED"));
    }
    let value = std::str::from_utf8(output).map_err(|_| refused("SOURCE_PATH_OUTSIDE_SCOPE"))?;
    let parts = value.split_terminator('\0').collect::<Vec<_>>();
    if parts.len() > MAX_FILES {
        return Err(refused("SOURCE_LIMIT_EXCEEDED"));
    }
    Ok(parts.into_iter().map(str::to_owned))
}

fn tracked(paths: &mut BTreeMap<String, bool>, output: &[u8], stage: bool) -> io::Result<()> {
    for entry in records(output)? {
        let (meta, path) = entry
            .split_once('\t')
            .ok_or_else(|| refused("SOURCE_GIT_FAILED"))?;
        let mode = meta.split_ascii_whitespace().next();
        if mode == Some("160000") || !matches!(mode, Some("100644" | "100755" | "120000")) {
            return Err(refused("SOURCE_UNSUPPORTED_ENTRY"));
        }
        if stage && meta.split_ascii_whitespace().nth(2) != Some("0") {
            return Err(refused("SOURCE_UNSUPPORTED_ENTRY"));
        }
        relative(path)?;
        paths.insert(path.to_owned(), true);
    }
    Ok(())
}

fn capture_entry(
    root: &File,
    path: &str,
    may_be_deleted: bool,
    destination: &mut ArchiveWriter<impl Write>,
) -> io::Result<Entry> {
    relative(path)?;
    let leaf = Leaf::at(root, path).and_then(|leaf| Ok((leaf.stat()?, leaf)));
    let (stat, leaf) = match leaf {
        Ok(value) => value,
        Err(error) if may_be_deleted && error.kind() == io::ErrorKind::NotFound => {
            return Ok(Entry::Deleted);
        }
        Err(error) if error.raw_os_error() == Some(libc::ENOTDIR) => {
            if may_be_deleted && under_regular_file(root, path)? {
                return Ok(Entry::Deleted);
            }
            return Err(refused("SOURCE_PATH_OUTSIDE_SCOPE"));
        }
        Err(error) => return Err(error),
    };
    match stat.kind() {
        libc::S_IFREG if stat.links == 1 => {
            let offset = destination.bytes;
            if stat.size > MAX_BYTES - offset {
                return Err(refused("SOURCE_LIMIT_EXCEEDED"));
            }
            let sha256 = hash_file(&leaf, &stat, destination)?;
            Ok(Entry::File {
                offset,
                size: stat.size,
                executable: stat.mode & 0o111 != 0,
                sha256,
            })
        }
        libc::S_IFLNK if stat.links == 1 => {
            let target = leaf.read_link(&stat)?;
            if leaf.stat()? != stat {
                return Err(refused("SOURCE_CHANGED"));
            }
            Ok(Entry::Symlink {
                sha256: sha(target.as_bytes()),
                target,
            })
        }
        libc::S_IFDIR if may_be_deleted => Ok(Entry::Deleted),
        _ => Err(refused("SOURCE_UNSUPPORTED_ENTRY")),
    }
}

fn under_regular_file(root: &File, path: &str) -> io::Result<bool> {
    // ENOTDIR identifies a non-directory ancestor. Confirm it is a regular
    // replacement through the pinned root before recording the deletion.
    for (end, _) in path.match_indices('/') {
        let prefix = &path[..end];
        match Leaf::at(root, prefix)?.stat()?.kind() {
            libc::S_IFDIR => (),
            libc::S_IFREG => return Ok(true),
            _ => return Ok(false),
        }
    }
    Err(refused("SOURCE_CHANGED"))
}

fn hash_file(leaf: &Leaf<'_>, stat: &Observation, mut writer: impl Write) -> io::Result<String> {
    let mut file = leaf.open_file(stat)?;
    let mut remaining = stat.size;
    let mut hash = Context::new(&SHA256);
    let mut buffer = [0_u8; 64 * 1024];
    while remaining > 0 {
        let count = remaining.min(buffer.len() as u64) as usize;
        file.read_exact(&mut buffer[..count])?;
        writer.write_all(&buffer[..count])?;
        hash.update(&buffer[..count]);
        remaining -= count as u64;
    }
    if file.read(&mut buffer[..1])? != 0
        || Observation::from(&file.metadata()?) != *stat
        || leaf.stat()? != *stat
    {
        return Err(refused("SOURCE_CHANGED"));
    }
    Ok(hex(hash.finish().as_ref()))
}

fn instructions(files: &BTreeMap<String, Entry>) -> io::Result<Vec<Value>> {
    let directories: BTreeSet<_> = files
        .iter()
        .filter(|(_, entry)| !matches!(entry, Entry::Deleted))
        .flat_map(|(path, _)| path.match_indices('/').map(|(at, _)| &path[..at]))
        .collect();
    let mut refs = Vec::new();
    for (path, entry) in files {
        let is_instruction = matches!(path.rsplit('/').next(), Some("AGENTS.md" | "CLAUDE.md"));
        match entry {
            Entry::File { sha256, .. } if is_instruction => {
                refs.push(json!({"path":path,"sha256":sha256}));
            }
            Entry::Symlink { .. } => {
                let (resolved, chain) = resolve(files, &directories, path)?;
                if is_instruction {
                    let Some(Entry::File { sha256, .. }) = files.get(&resolved) else {
                        return Err(refused("SOURCE_UNSUPPORTED_ENTRY"));
                    };
                    refs.push(json!({"path":path,"resolved_path":resolved,"link_chain":chain,"sha256":sha256}));
                }
            }
            _ => {}
        }
    }
    if serde_json::to_vec(&refs).map_err(io::Error::other)?.len() > 32 * 1024 {
        return Err(refused("SOURCE_LIMIT_EXCEEDED"));
    }
    Ok(refs)
}

fn resolve(
    files: &BTreeMap<String, Entry>,
    directories: &BTreeSet<&str>,
    path: &str,
) -> io::Result<(String, Vec<Value>)> {
    let mut pending: VecDeque<String> = path.split('/').map(str::to_owned).collect();
    let mut resolved: Vec<String> = Vec::new();
    let mut chain = Vec::new();
    while let Some(part) = pending.pop_front() {
        match part.as_str() {
            "." => continue,
            ".." if resolved.pop().is_some() => continue,
            ".." => return Err(refused("SOURCE_PATH_OUTSIDE_SCOPE")),
            _ => {
                relative(&part)?;
                resolved.push(part);
            }
        }
        let current = resolved.join("/");
        match files.get(&current) {
            Some(Entry::Symlink { target, sha256 }) => {
                if chain.len() == MAX_LINKS
                    || target.starts_with('/')
                    || target.is_empty()
                    || target.ends_with('/')
                    || target.contains("//")
                {
                    return Err(refused("SOURCE_PATH_OUTSIDE_SCOPE"));
                }
                chain.push(json!({"path":current,"target":target,"sha256":sha256}));
                resolved.pop();
                for segment in target.split('/').rev() {
                    pending.push_front(segment.to_owned());
                }
            }
            Some(Entry::File { .. }) if pending.is_empty() => {}
            _ if directories.contains(current.as_str()) => {}
            _ => return Err(refused("SOURCE_PATH_OUTSIDE_SCOPE")),
        }
    }
    Ok((resolved.join("/"), chain))
}

struct ArchiveWriter<W> {
    destination: W,
    hash: Option<Context>,
    bytes: u64,
}

fn replay_writer() -> ArchiveWriter<io::Sink> {
    ArchiveWriter {
        destination: io::sink(),
        hash: None,
        bytes: MAGIC.len() as u64,
    }
}

impl<W: Write> Write for ArchiveWriter<W> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if buffer.len() as u64 > MAX_BYTES - self.bytes {
            return Err(refused("SOURCE_LIMIT_EXCEEDED"));
        }
        let count = self.destination.write(buffer)?;
        if let Some(hash) = &mut self.hash {
            hash.update(&buffer[..count]);
        }
        self.bytes += count as u64;
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.destination.flush()
    }
}

fn sha(value: &[u8]) -> String {
    hex(digest(&SHA256, value).as_ref())
}

pub(super) fn hex(value: &[u8]) -> String {
    const HEX: &[u8] = b"0123456789abcdef";
    let mut encoded = String::with_capacity(value.len() * 2);
    for &byte in value {
        encoded.push(HEX[(byte >> 4) as usize] as char);
        encoded.push(HEX[(byte & 0xf) as usize] as char);
    }
    encoded
}

#[cfg(test)]
mod tests;
