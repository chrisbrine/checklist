//! Plan a reproducible Git catalog before writing any archive bytes, then stream
//! every captured file once while verifying observations (CL-994).

use super::{
    ArchiveWriter, CaptureSelection, Catalog, Entry, MAGIC, MAX_BYTES, MAX_FILES, Paths,
    git_boundary, hash_file, insert_untracked, instructions::instructions, records_with_dim,
    scope::inventory_scoped, sha, tracked, under_regular_file,
};
use crate::source_capture::{
    git::Git,
    paths::{Leaf, Observation, refused, relative},
};
use checklist_domain::source_capture::{SourceLimitDetails, SourceRelevance, limit_error};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{self, Write},
};

const ZERO_SHA: &str = "0000000000000000000000000000000000000000000000000000000000000000";

pub(super) struct PlannedFile {
    pub(super) path: String,
    pub(super) kind: PlannedKind,
}

pub(super) enum PlannedKind {
    File { observation: Observation, offset: u64, size: u64, executable: bool },
    Deleted,
    Symlink { observation: Observation, target: String, sha256: String },
}

pub(super) struct CapturePlan {
    pub(super) base_revision: Option<String>,
    pub(super) index_sha256: String,
    pub(super) index_observation: Option<Observation>,
    pub(super) additional_paths: Vec<String>,
    pub(super) include_paths: Vec<String>,
    pub(super) relevance: Option<SourceRelevance>,
    pub(super) tracked_keys: BTreeSet<String>,
    pub(super) untracked: Vec<String>,
    pub(super) extra_dirs: BTreeSet<String>,
    pub(super) entries: Vec<PlannedFile>,
}

struct CollectedInventory {
    paths: Paths,
    tracked_keys: BTreeSet<String>,
    untracked: Vec<String>,
    include_paths: Vec<String>,
    extra_dirs: BTreeSet<String>,
    relevance: Option<SourceRelevance>,
}

pub(super) fn build_plan(
    root: &File,
    git: &Git,
    selection: CaptureSelection<'_>,
) -> io::Result<CapturePlan> {
    let (index_sha256, index_observation) = git_boundary(root, git)?;
    let base_revision = git.head(root)?;
    let additional_set: BTreeSet<String> = selection.additional_paths.iter().cloned().collect();
    let inv = collect_inventory(root, git, base_revision.as_deref(), selection, &additional_set)?;
    if inv.paths.len() > MAX_FILES {
        return Err(limit_error(SourceLimitDetails::file_count(
            "file_count",
            inv.paths.len() as u64,
            MAX_FILES as u64,
        )));
    }
    let (entries, total_file_bytes) = plan_entries(root, inv.paths, &additional_set)?;
    let plan = CapturePlan {
        base_revision,
        index_sha256,
        index_observation,
        additional_paths: additional_set.into_iter().collect(),
        include_paths: inv.include_paths,
        relevance: inv.relevance,
        tracked_keys: inv.tracked_keys,
        untracked: inv.untracked,
        extra_dirs: inv.extra_dirs,
        entries,
    };
    verify_prewrite_budgets(&plan, total_file_bytes)?;
    Ok(plan)
}

fn collect_inventory(
    root: &File,
    git: &Git,
    base_revision: Option<&str>,
    selection: CaptureSelection<'_>,
    additional_set: &BTreeSet<String>,
) -> io::Result<CollectedInventory> {
    if selection.include_paths.is_empty() {
        let (mut paths, tracked_keys, untracked) = inventory_whole(root, git, base_revision)?;
        for path in additional_set {
            paths.insert(path.clone(), false);
        }
        return Ok(CollectedInventory {
            paths,
            tracked_keys,
            untracked,
            include_paths: Vec::new(),
            extra_dirs: BTreeSet::new(),
            relevance: None,
        });
    }
    let scoped = inventory_scoped(
        root,
        git,
        base_revision,
        selection.include_paths,
        selection.additional_paths,
    )?;
    Ok(CollectedInventory {
        paths: scoped.paths,
        tracked_keys: scoped.tracked_keys,
        untracked: scoped.untracked,
        include_paths: scoped.include_paths,
        extra_dirs: scoped.extra_dirs,
        relevance: Some(scoped.relevance),
    })
}

pub(super) fn write_plan(
    root: &File,
    plan: &CapturePlan,
    destination: &mut ArchiveWriter<impl Write>,
) -> io::Result<(Catalog, Vec<Value>)> {
    destination.write_all(MAGIC)?;
    let mut files = BTreeMap::new();
    for planned in &plan.entries {
        let entry = write_planned_entry(root, planned, destination)?;
        files.insert(planned.path.clone(), entry);
    }
    let instruction_refs = instructions(&files, &plan.extra_dirs)?;
    let catalog = Catalog {
        base_revision: plan.base_revision.clone(),
        index_sha256: plan.index_sha256.clone(),
        additional_paths: plan.additional_paths.clone(),
        scope: plan.relevance.clone(),
        files,
    };
    Ok((catalog, instruction_refs))
}

fn write_planned_entry(
    root: &File,
    planned: &PlannedFile,
    destination: &mut ArchiveWriter<impl Write>,
) -> io::Result<Entry> {
    match &planned.kind {
        PlannedKind::File { observation, offset, size, executable } => {
            if destination.bytes != *offset {
                return Err(refused("SOURCE_CHANGED"));
            }
            let leaf = Leaf::at(root, &planned.path)?;
            let sha256 = hash_file(&leaf, observation, destination)?;
            Ok(Entry::File { offset: *offset, size: *size, executable: *executable, sha256 })
        }
        PlannedKind::Deleted => Ok(Entry::Deleted),
        PlannedKind::Symlink { target, sha256, .. } => {
            Ok(Entry::Symlink { target: target.clone(), sha256: sha256.clone() })
        }
    }
}

fn plan_entries(
    root: &File,
    paths: Paths,
    additional: &BTreeSet<String>,
) -> io::Result<(Vec<PlannedFile>, u64)> {
    let mut entries = Vec::with_capacity(paths.len());
    let mut offset = MAGIC.len() as u64;
    let mut total_file_bytes = 0u64;
    for (path, may_be_deleted) in paths {
        let explicit = additional.contains(&path);
        let kind = inspect_entry(root, &path, may_be_deleted, offset)
            .map_err(|error| selection_error(error, explicit))?;
        if let PlannedKind::File { size, .. } = kind {
            offset = offset.saturating_add(size);
            total_file_bytes = total_file_bytes.saturating_add(size);
        }
        entries.push(PlannedFile { path, kind });
    }
    Ok((entries, total_file_bytes))
}

fn inspect_entry(root: &File, path: &str, may_be_deleted: bool, offset: u64) -> io::Result<PlannedKind> {
    relative(path)?;
    let Some((leaf, stat)) = stat_or_deleted(root, path, may_be_deleted)? else {
        return Ok(PlannedKind::Deleted);
    };
    plan_stat(&leaf, stat, may_be_deleted, offset)
}

fn stat_or_deleted<'a>(
    root: &'a File,
    path: &str,
    may_be_deleted: bool,
) -> io::Result<Option<(Leaf<'a>, Observation)>> {
    let leaf = Leaf::at(root, path)?;
    match leaf.stat() {
        Ok(stat) => Ok(Some((leaf, stat))),
        Err(error) if may_be_deleted && error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) if error.raw_os_error() == Some(libc::ENOTDIR) => {
            if may_be_deleted && under_regular_file(root, path)? {
                return Ok(None);
            }
            Err(refused("SOURCE_PATH_OUTSIDE_SCOPE"))
        }
        Err(error) => Err(error),
    }
}

fn plan_stat(
    leaf: &Leaf<'_>,
    stat: Observation,
    may_be_deleted: bool,
    offset: u64,
) -> io::Result<PlannedKind> {
    match stat.kind() {
        libc::S_IFREG if stat.links == 1 => Ok(PlannedKind::File {
            size: stat.size,
            executable: stat.mode & 0o111 != 0,
            observation: stat,
            offset,
        }),
        libc::S_IFLNK if stat.links == 1 => {
            let target = leaf.read_link(&stat)?;
            if leaf.stat()? != stat {
                return Err(refused("SOURCE_CHANGED"));
            }
            Ok(PlannedKind::Symlink { sha256: sha(target.as_bytes()), target, observation: stat })
        }
        libc::S_IFDIR if may_be_deleted => Ok(PlannedKind::Deleted),
        _ => Err(refused("SOURCE_UNSUPPORTED_ENTRY")),
    }
}

fn verify_prewrite_budgets(plan: &CapturePlan, total_file_bytes: u64) -> io::Result<()> {
    let min_bytes = (MAGIC.len() as u64).saturating_add(total_file_bytes).saturating_add(8);
    if min_bytes > MAX_BYTES {
        return Err(limit_error(SourceLimitDetails::archive_bytes(min_bytes, MAX_BYTES)));
    }
    let preview_files = build_preview_files(&plan.entries);
    // Validate symlink containment and instruction_refs byte cap before writing any bytes.
    let _ = instructions(&preview_files, &plan.extra_dirs)?;
    let preview_catalog = Catalog {
        base_revision: plan.base_revision.clone(),
        index_sha256: plan.index_sha256.clone(),
        additional_paths: plan.additional_paths.clone(),
        scope: plan.relevance.clone(),
        files: preview_files,
    };
    let catalog_bytes = serde_jcs::to_vec(&preview_catalog).map_err(io::Error::other)?.len() as u64;
    let total_bytes = min_bytes.saturating_add(catalog_bytes);
    if total_bytes > MAX_BYTES {
        return Err(limit_error(SourceLimitDetails::archive_bytes(total_bytes, MAX_BYTES)));
    }
    Ok(())
}

fn build_preview_files(entries: &[PlannedFile]) -> BTreeMap<String, Entry> {
    entries.iter().map(|planned| {
        let entry = match &planned.kind {
            PlannedKind::File { offset, size, executable, .. } => Entry::File {
                offset: *offset, size: *size, executable: *executable, sha256: ZERO_SHA.into(),
            },
            PlannedKind::Deleted => Entry::Deleted,
            PlannedKind::Symlink { target, sha256, .. } => {
                Entry::Symlink { target: target.clone(), sha256: sha256.clone() }
            }
        };
        (planned.path.clone(), entry)
    }).collect()
}

fn selection_error(error: io::Error, explicit: bool) -> io::Error {
    if explicit && (error.kind() == io::ErrorKind::NotFound || error.to_string() == "SOURCE_UNSUPPORTED_ENTRY") {
        return refused("SOURCE_ADDITIONAL_FILE_REQUIRED");
    }
    error
}

fn inventory_whole(
    root: &File,
    git: &Git,
    base_revision: Option<&str>,
) -> io::Result<(Paths, BTreeSet<String>, Vec<String>)> {
    let mut paths = BTreeMap::new();
    if let Some(base) = base_revision {
        let tree = git.run(root, &["ls-tree", "-rz", base])?;
        tracked(root, &mut paths, &tree, false)?;
    }
    let index = git.run(root, &["ls-files", "--stage", "-z"])?;
    tracked(root, &mut paths, &index, true)?;
    let tracked_keys = paths.keys().cloned().collect();
    let untracked = git.run(root, &["ls-files", "--others", "--exclude-standard", "-z"])?;
    insert_untracked(root, &mut paths, records_with_dim(&untracked, "untracked_files_count")?)?;
    let untracked_paths = paths.iter().filter(|(_, is_tracked)| !**is_tracked).map(|(p, _)| p.clone()).collect();
    Ok((paths, tracked_keys, untracked_paths))
}
