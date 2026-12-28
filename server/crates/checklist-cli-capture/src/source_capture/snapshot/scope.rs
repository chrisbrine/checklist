//! Bounded scoped inventory, project-instruction inclusion, and symlink expansion
//! for large shared Git repositories (CL-994).

mod excluded;

use super::{
    MAX_FILES, MAX_LINKS, Paths, insert_untracked,
    instructions::{push_relative_target, step_relative_path},
    is_broker_attachment, records_with_dim, tracked,
};
use crate::source_capture::{
    git::Git,
    paths::{Leaf, refused, relative},
};
use checklist_domain::{
    source_capture::{SourceLimitDetails, SourceRelevance, limit_error},
    source_instructions::is_project_instruction,
};
use excluded::{build_relevance, collect_excluded_edits};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs::File,
    io,
};

const INSTRUCTION_GLOBS: [&str; 3] = [
    ":(glob)**/AGENTS.md",
    ":(glob)**/CLAUDE.md",
    ":(glob)**/docs/agents/*.md",
];
const PATHSPEC_BATCH_COUNT: usize = 256;
const PATHSPEC_BATCH_BYTES: usize = 64 * 1024;

pub(super) struct ScopedInventory {
    pub(super) paths: Paths,
    pub(super) tracked_keys: BTreeSet<String>,
    pub(super) untracked: Vec<String>,
    pub(super) include_paths: Vec<String>,
    pub(super) extra_dirs: BTreeSet<String>,
    pub(super) relevance: SourceRelevance,
}

pub(super) fn inventory_scoped(
    root: &File,
    git: &Git,
    base_revision: Option<&str>,
    raw_includes: &[String],
    additional: &[String],
) -> io::Result<ScopedInventory> {
    let include_paths: Vec<String> = raw_includes
        .iter()
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut paths = BTreeMap::new();
    collect_scoped_git(root, git, base_revision, &include_paths, &mut paths)?;
    collect_instruction_paths(root, git, base_revision, &mut paths)?;
    let tracked_keys = paths
        .iter()
        .filter(|(_, tracked)| **tracked)
        .map(|(path, _)| path.clone())
        .collect();
    let untracked = paths
        .iter()
        .filter(|(_, tracked)| !**tracked)
        .map(|(path, _)| path.clone())
        .collect();
    for path in additional {
        paths.insert(path.clone(), false);
    }
    verify_include_matches(&include_paths, &paths)?;
    let mut extra_dirs = BTreeSet::new();
    expand_symlink_targets(root, &mut paths, &mut extra_dirs)?;
    if paths.len() > MAX_FILES {
        return Err(limit_error(SourceLimitDetails::file_count(
            "file_count",
            paths.len() as u64,
            MAX_FILES as u64,
        )));
    }
    let excluded = collect_excluded_edits(root, git, &paths)?;
    let relevance = build_relevance(&include_paths, paths.len() as u64, excluded)?;
    Ok(ScopedInventory {
        paths,
        tracked_keys,
        untracked,
        include_paths,
        extra_dirs,
        relevance,
    })
}

pub(super) fn scoped_untracked(
    root: &File,
    git: &Git,
    include_paths: &[String],
) -> io::Result<BTreeSet<String>> {
    let mut paths = BTreeMap::new();
    for batch in pathspec_batches(include_paths) {
        let mut args = vec!["ls-files", "--others", "--exclude-standard", "-z", "--"];
        args.extend(batch.iter().map(String::as_str));
        let raw = git.run_literal(root, &args)?;
        insert_untracked(
            root,
            &mut paths,
            records_with_dim(&raw, "untracked_files_count")?,
        )?;
    }
    let mut inst_args = vec!["ls-files", "--others", "--exclude-standard", "-z", "--"];
    inst_args.extend(INSTRUCTION_GLOBS);
    let raw = git.run(root, &inst_args)?;
    let iter = records_with_dim(&raw, "untracked_files_count")?
        .filter(|path| is_project_instruction(path));
    insert_untracked(root, &mut paths, iter)?;
    Ok(paths.into_keys().collect())
}

fn collect_scoped_git(
    root: &File,
    git: &Git,
    base_revision: Option<&str>,
    include_paths: &[String],
    paths: &mut Paths,
) -> io::Result<()> {
    for batch in pathspec_batches(include_paths) {
        if let Some(base) = base_revision {
            let mut args = vec!["ls-tree", "-rz", base, "--"];
            args.extend(batch.iter().map(String::as_str));
            let tree = git.run_literal(root, &args)?;
            tracked(root, paths, &tree, false)?;
        }
        let mut stage_args = vec!["ls-files", "--stage", "-z", "--"];
        stage_args.extend(batch.iter().map(String::as_str));
        let index = git.run_literal(root, &stage_args)?;
        tracked(root, paths, &index, true)?;

        let mut other_args = vec!["ls-files", "--others", "--exclude-standard", "-z", "--"];
        other_args.extend(batch.iter().map(String::as_str));
        let untracked = git.run_literal(root, &other_args)?;
        insert_untracked(
            root,
            paths,
            records_with_dim(&untracked, "untracked_files_count")?,
        )?;
    }
    Ok(())
}

fn collect_instruction_paths(
    root: &File,
    git: &Git,
    base_revision: Option<&str>,
    paths: &mut Paths,
) -> io::Result<()> {
    let mut stage_args = vec!["ls-files", "--stage", "-z", "--"];
    stage_args.extend(INSTRUCTION_GLOBS);
    let staged = git.run(root, &stage_args)?;
    let mut found = BTreeMap::new();
    tracked(root, &mut found, &staged, true)?;
    paths.extend(found.into_iter().filter(|(p, _)| is_project_instruction(p)));
    let mut other_args = vec!["ls-files", "--others", "--exclude-standard", "-z", "--"];
    other_args.extend(INSTRUCTION_GLOBS);
    let others = git.run(root, &other_args)?;
    let iter = records_with_dim(&others, "untracked_files_count")?
        .filter(|path| is_project_instruction(path));
    insert_untracked(root, paths, iter)?;
    if let Some(base) = base_revision {
        collect_deleted_instructions(root, git, base, paths)?;
    }
    Ok(())
}

fn collect_deleted_instructions(
    root: &File,
    git: &Git,
    base: &str,
    paths: &mut Paths,
) -> io::Result<()> {
    let mut args = vec!["diff-index", "--cached", "--name-status", "-z", base, "--"];
    args.extend(INSTRUCTION_GLOBS);
    let raw = git.run(root, &args)?;
    let mut tokens = records_with_dim(&raw, "tracked_files_count")?;
    while let Some(status) = tokens.next() {
        let Some(path) = tokens.next() else {
            return Err(refused("SOURCE_GIT_FAILED"));
        };
        if !status.starts_with('D') || !is_project_instruction(&path) {
            continue;
        }
        relative(&path)?;
        if !is_broker_attachment(root, &path)? {
            paths.insert(path, true);
        }
    }
    Ok(())
}

fn verify_include_matches(include_paths: &[String], paths: &Paths) -> io::Result<()> {
    for scope in include_paths {
        let prefix = format!("{scope}/");
        let matched = paths.contains_key(scope)
            || paths
                .range(prefix.clone()..)
                .next()
                .is_some_and(|(key, _)| key.starts_with(&prefix));
        if !matched {
            return Err(refused("SOURCE_SCOPE_PATH_NOT_FOUND"));
        }
    }
    Ok(())
}

fn expand_symlink_targets(
    root: &File,
    paths: &mut Paths,
    extra_dirs: &mut BTreeSet<String>,
) -> io::Result<()> {
    let initial: Vec<String> = paths.keys().cloned().collect();
    for path in initial {
        let Ok(stat) = Leaf::at(root, &path)?.stat() else { continue };
        if stat.kind() == libc::S_IFLNK {
            walk_symlink_chain(root, &path, paths, extra_dirs)?;
        }
    }
    Ok(())
}

fn walk_symlink_chain(
    root: &File,
    start: &str,
    paths: &mut Paths,
    extra_dirs: &mut BTreeSet<String>,
) -> io::Result<()> {
    let mut pending: VecDeque<String> = start.split('/').map(str::to_owned).collect();
    let mut resolved: Vec<String> = Vec::new();
    let mut hops = 0usize;
    while let Some(part) = pending.pop_front() {
        let Some(current) = step_relative_path(part, &mut resolved)? else { continue };
        visit_symlink_node(
            root,
            current,
            (&mut resolved, &mut pending, &mut hops),
            (paths, extra_dirs),
        )?;
    }
    Ok(())
}

fn visit_symlink_node(
    root: &File,
    current: String,
    state: (&mut Vec<String>, &mut VecDeque<String>, &mut usize),
    (paths, extra_dirs): (&mut Paths, &mut BTreeSet<String>),
) -> io::Result<()> {
    let leaf = Leaf::at(root, &current)?;
    let stat = leaf.stat().map_err(|_| refused("SOURCE_PATH_OUTSIDE_SCOPE"))?;
    match stat.kind() {
        libc::S_IFLNK if stat.links == 1 => follow_symlink(&leaf, &stat, current, state, paths),
        libc::S_IFREG if stat.links == 1 && state.1.is_empty() => {
            paths.entry(current).or_insert(false);
            Ok(())
        }
        libc::S_IFDIR => {
            if state.1.is_empty() {
                record_dir_prefixes(&current, extra_dirs);
            }
            Ok(())
        }
        _ => Err(refused("SOURCE_PATH_OUTSIDE_SCOPE")),
    }
}

fn follow_symlink(
    leaf: &Leaf<'_>,
    stat: &crate::source_capture::paths::Observation,
    current: String,
    (resolved, pending, hops): (&mut Vec<String>, &mut VecDeque<String>, &mut usize),
    paths: &mut Paths,
) -> io::Result<()> {
    *hops += 1;
    if *hops > MAX_LINKS {
        return Err(refused("SOURCE_PATH_OUTSIDE_SCOPE"));
    }
    push_relative_target(&leaf.read_link(stat)?, resolved, pending)?;
    paths.entry(current).or_insert(false);
    Ok(())
}

fn record_dir_prefixes(dir: &str, extra_dirs: &mut BTreeSet<String>) {
    extra_dirs.insert(dir.to_owned());
    for (at, _) in dir.match_indices('/') {
        extra_dirs.insert(dir[..at].to_owned());
    }
}

fn pathspec_batches(paths: &[String]) -> Vec<&[String]> {
    let mut batches = Vec::new();
    let mut start = 0usize;
    while start < paths.len() {
        let len = next_batch_len(&paths[start..]);
        batches.push(&paths[start..start + len]);
        start += len;
    }
    batches
}

fn next_batch_len(remaining: &[String]) -> usize {
    let mut len = 0usize;
    let mut bytes = 0usize;
    while len < remaining.len() && len < PATHSPEC_BATCH_COUNT {
        let next_bytes = bytes + remaining[len].len() + 1;
        if len > 0 && next_bytes > PATHSPEC_BATCH_BYTES {
            break;
        }
        bytes = next_bytes;
        len += 1;
    }
    len
}
