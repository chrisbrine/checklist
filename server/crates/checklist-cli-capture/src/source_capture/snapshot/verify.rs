//! Post-write consistency verification that reuses pinned inode/mtime/size
//! observations instead of re-hashing every unchanged file a second time (CL-994).

use super::{
    Catalog, Entry, hash_file, insert_untracked, records_with_dim,
    scan::{CapturePlan, PlannedKind},
    scope::scoped_untracked,
    under_regular_file,
};
use crate::source_capture::{
    git::Git,
    paths::{Leaf, Observation, refused},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io,
    time::SystemTime,
};

pub(super) fn verify_unchanged(
    root: &File,
    git: &Git,
    plan: &CapturePlan,
    catalog: &Catalog,
    pass_start: SystemTime,
) -> io::Result<()> {
    let verify_now = SystemTime::now();
    if git.head(root)? != catalog.base_revision {
        return Err(refused("SOURCE_CHANGED"));
    }
    verify_index(root, plan, catalog, pass_start, verify_now)?;
    verify_untracked(root, git, plan)?;
    verify_entries(root, plan, catalog, pass_start, verify_now)
}

fn verify_index(
    root: &File,
    plan: &CapturePlan,
    catalog: &Catalog,
    pass_start: SystemTime,
    verify_now: SystemTime,
) -> io::Result<()> {
    let index = Leaf::at(root, ".git/index")?;
    match (&plan.index_observation, index.stat()) {
        (None, Err(err)) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        (Some(expected), Ok(current)) if current == *expected => {
            if expected.is_racy(pass_start, verify_now)
                && hash_file(&index, expected, io::sink())? != catalog.index_sha256
            {
                return Err(refused("SOURCE_CHANGED"));
            }
            Ok(())
        }
        _ => Err(refused("SOURCE_CHANGED")),
    }
}

fn verify_untracked(root: &File, git: &Git, plan: &CapturePlan) -> io::Result<()> {
    let current = if plan.include_paths.is_empty() {
        whole_untracked(root, git)?
    } else {
        scoped_untracked(root, git, &plan.include_paths)?
    };
    let filtered: Vec<String> = current
        .into_iter()
        .filter(|path| !plan.tracked_keys.contains(path))
        .collect();
    if filtered != plan.untracked {
        return Err(refused("SOURCE_CHANGED"));
    }
    Ok(())
}

fn whole_untracked(root: &File, git: &Git) -> io::Result<BTreeSet<String>> {
    let raw = git.run(root, &["ls-files", "--others", "--exclude-standard", "-z"])?;
    let mut paths = BTreeMap::new();
    insert_untracked(
        root,
        &mut paths,
        records_with_dim(&raw, "untracked_files_count")?,
    )?;
    Ok(paths.into_keys().collect())
}

fn verify_entries(
    root: &File,
    plan: &CapturePlan,
    catalog: &Catalog,
    pass_start: SystemTime,
    verify_now: SystemTime,
) -> io::Result<()> {
    let times = (pass_start, verify_now);
    for planned in &plan.entries {
        verify_planned_entry(root, planned, catalog, times)?;
    }
    Ok(())
}

fn verify_planned_entry(
    root: &File,
    planned: &super::scan::PlannedFile,
    catalog: &Catalog,
    times: (SystemTime, SystemTime),
) -> io::Result<()> {
    match &planned.kind {
        PlannedKind::File { observation, .. } => {
            let Some(Entry::File { sha256, .. }) = catalog.files.get(&planned.path) else {
                return Err(refused("SOURCE_CHANGED"));
            };
            verify_file(root, &planned.path, observation, sha256, times)
        }
        PlannedKind::Symlink { observation, target, .. } => {
            verify_symlink(root, &planned.path, observation, target, times)
        }
        PlannedKind::Deleted => {
            if !is_still_deleted(root, &planned.path)? {
                return Err(refused("SOURCE_CHANGED"));
            }
            Ok(())
        }
    }
}

fn stat_unchanged<'a>(
    root: &'a File,
    path: &str,
    expected: &Observation,
) -> io::Result<Leaf<'a>> {
    let leaf = Leaf::at(root, path)?;
    let current = leaf.stat().map_err(|_| refused("SOURCE_CHANGED"))?;
    if current != *expected {
        return Err(refused("SOURCE_CHANGED"));
    }
    Ok(leaf)
}

fn verify_file(
    root: &File,
    path: &str,
    expected: &Observation,
    expected_sha: &str,
    times: (SystemTime, SystemTime),
) -> io::Result<()> {
    let leaf = stat_unchanged(root, path, expected)?;
    if expected.is_racy(times.0, times.1)
        && hash_file(&leaf, expected, io::sink())? != expected_sha
    {
        return Err(refused("SOURCE_CHANGED"));
    }
    Ok(())
}

fn verify_symlink(
    root: &File,
    path: &str,
    expected: &Observation,
    expected_target: &str,
    times: (SystemTime, SystemTime),
) -> io::Result<()> {
    let leaf = stat_unchanged(root, path, expected)?;
    if expected.is_racy(times.0, times.1) && leaf.read_link(expected)? != expected_target {
        return Err(refused("SOURCE_CHANGED"));
    }
    Ok(())
}

fn is_still_deleted(root: &File, path: &str) -> io::Result<bool> {
    match Leaf::at(root, path).and_then(|leaf| leaf.stat()) {
        Ok(stat) => Ok(stat.kind() == libc::S_IFDIR),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(error) if error.raw_os_error() == Some(libc::ENOTDIR) => under_regular_file(root, path),
        Err(_) => Ok(false),
    }
}
