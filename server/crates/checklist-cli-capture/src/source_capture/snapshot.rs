use super::{
    git::Git,
    paths::{Leaf, Observation, refused, relative},
    provenance::{insert_untracked, is_broker_attachment},
    workspace::{BoundWorkspace, unnamed_stage},
};
use checklist_domain::source_capture::{
    MAX_INCLUDE_PATHS, MAX_SOURCE_BYTES as MAX_BYTES, MAX_SOURCE_FILES as MAX_FILES,
    SourceLimitDetails, SourceRelevance, limit_error,
};
use ring::digest::{Context, SHA256, digest};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, Read, Seek, Write},
    time::SystemTime,
};

mod boundary;
mod instructions;
mod scan;
mod scope;
mod verify;
use boundary::git_boundary;
use scan::{build_plan, write_plan};
use verify::verify_unchanged;

const MAX_LINKS: usize = 32;
const MAGIC: &[u8] = b"checklist-source/1\n";

/// Caller-supplied path selection for whole-workspace or bounded scoped capture.
#[derive(Clone, Copy, Debug, Default)]
pub struct CaptureSelection<'a> {
    pub include_paths: &'a [String],
    pub additional_paths: &'a [String],
}

/// Capture into an unnamed file that is released when its last descriptor closes.
/// The upload starts at offset zero and uses the returned length and digest.
pub fn stage(
    workspace: &BoundWorkspace,
    selection: CaptureSelection<'_>,
    verify_conversation: impl Fn() -> io::Result<()>,
) -> io::Result<(File, CapturedSource)> {
    let mut archive = unnamed_stage()?;
    let metadata = capture(
        workspace,
        selection,
        &mut archive,
        verify_conversation,
        Git::select,
    )?;
    archive.rewind()?;
    Ok((archive, metadata))
}

/// Capture with the trusted host Git into the helper's empty output. The caller
/// rewinds it and discards it on error. On any refusal, `output` is truncated to
/// zero bytes so no partial archive remains.
pub fn stage_into(
    workspace: &BoundWorkspace,
    selection: CaptureSelection<'_>,
    output: &mut File,
    verify_conversation: impl Fn() -> io::Result<()>,
) -> io::Result<CapturedSource> {
    match capture(
        workspace,
        selection,
        &mut *output,
        verify_conversation,
        Git::host,
    ) {
        Ok(captured) => Ok(captured),
        Err(error) => {
            let _ = output.set_len(0);
            let _ = output.rewind();
            Err(error)
        }
    }
}

/// Object proof and signed metadata. The upload must use this exact length and
/// SHA-256 and the broker must discard the stage on any error.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CapturedSource {
    bytes: u64,
    archive_sha256: String,
    sha256: String,
    base_revision: Option<String>,
    index_sha256: String,
    git_path: String,
    git_version: String,
    instruction_refs: Vec<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    relevance: Option<SourceRelevance>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    warnings: Vec<Value>,
}

#[derive(PartialEq, Serialize)]
struct Catalog {
    base_revision: Option<String>,
    index_sha256: String,
    additional_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    scope: Option<SourceRelevance>,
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
fn capture(
    workspace: &BoundWorkspace,
    selection: CaptureSelection<'_>,
    destination: impl Write,
    verify_conversation: impl Fn() -> io::Result<()>,
    select_git: impl FnOnce() -> io::Result<Git>,
) -> io::Result<CapturedSource> {
    validate_selection(selection)?;
    verify_conversation()?;
    workspace.verify()?;
    let git = select_git()?;
    let root = &workspace.descriptor;
    let git_version = read_git_version(root, &git)?;
    let pass_start = SystemTime::now();
    let plan = build_plan(root, &git, selection)?;
    let mut archive = ArchiveWriter {
        destination,
        hash: Some(Context::new(&SHA256)),
        bytes: 0,
        limit: MAX_BYTES,
    };
    let (catalog, instruction_refs) = write_plan(root, &plan, &mut archive)?;
    let encoded = serde_jcs::to_vec(&catalog).map_err(io::Error::other)?;
    archive.write_all(&encoded)?;
    archive.write_all(&(encoded.len() as u64).to_be_bytes())?;
    archive.flush()?;
    verify_unchanged(root, &git, &plan, &catalog, pass_start)?;
    workspace.verify()?;
    verify_conversation()?;
    Ok(CapturedSource {
        bytes: archive.bytes,
        archive_sha256: hex(archive.hash.expect("archive has a digest").finish().as_ref()),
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
        relevance: plan.relevance,
        warnings: capture_warnings(&plan.untracked),
    })
}

fn validate_selection(selection: CaptureSelection<'_>) -> io::Result<()> {
    if selection.additional_paths.len() > MAX_FILES {
        return Err(limit_error(SourceLimitDetails::file_count(
            "additional_paths_count",
            selection.additional_paths.len() as u64,
            MAX_FILES as u64,
        )));
    }
    if selection.include_paths.len() > MAX_INCLUDE_PATHS {
        return Err(limit_error(SourceLimitDetails::file_count(
            "include_paths_count",
            selection.include_paths.len() as u64,
            MAX_INCLUDE_PATHS as u64,
        )));
    }
    for path in selection
        .include_paths
        .iter()
        .chain(selection.additional_paths.iter())
    {
        relative(path)?;
    }
    Ok(())
}

fn read_git_version(root: &File, git: &Git) -> io::Result<String> {
    let version = git.run(root, &["--version"])?;
    std::str::from_utf8(&version)
        .ok()
        .map(str::trim_end)
        .filter(|v| v.starts_with("git version ") && v.len() <= 120)
        .map(str::to_owned)
        .ok_or_else(|| refused("SOURCE_GIT_FAILED"))
}

fn capture_warnings(untracked: &[String]) -> Vec<Value> {
    let paths: Vec<&str> = untracked.iter().map(String::as_str).collect();
    crate::evidence_workspace::detect_accidental_ticket_outputs(&paths)
}

fn records_with_dim(
    output: &[u8],
    dimension: &'static str,
) -> io::Result<impl Iterator<Item = String>> {
    if !output.is_empty() && output.last() != Some(&0) {
        return Err(refused("SOURCE_GIT_FAILED"));
    }
    let value = std::str::from_utf8(output).map_err(|_| refused("SOURCE_PATH_OUTSIDE_SCOPE"))?;
    let parts = value.split_terminator('\0').collect::<Vec<_>>();
    if parts.len() > MAX_FILES {
        return Err(limit_error(SourceLimitDetails::file_count(
            dimension,
            parts.len() as u64,
            MAX_FILES as u64,
        )));
    }
    Ok(parts.into_iter().map(str::to_owned))
}

type Paths = BTreeMap<String, bool>;

fn tracked(root: &File, out: &mut Paths, raw: &[u8], stage: bool) -> io::Result<()> {
    for entry in records_with_dim(raw, "tracked_files_count")? {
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
        if !is_broker_attachment(root, path)? {
            out.insert(path.to_owned(), true);
        }
    }
    Ok(())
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

/// Counts every archive byte (magic, file bytes, catalog and trailer) against `limit`.
struct ArchiveWriter<W> {
    destination: W,
    hash: Option<Context>,
    bytes: u64,
    limit: u64,
}

impl<W: Write> Write for ArchiveWriter<W> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if buffer.len() as u64 > self.limit - self.bytes {
            return Err(limit_error(SourceLimitDetails::archive_bytes(
                self.bytes.saturating_add(buffer.len() as u64),
                self.limit,
            )));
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
