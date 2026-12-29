//! Git-eligible symlink target expansion and directory boundary checks for scoped capture (CL-994).

use super::super::{
    MAX_LINKS, Paths,
    instructions::{push_relative_target, step_relative_path},
    is_broker_attachment, records_with_dim,
};
use crate::source_capture::{
    git::Git,
    paths::{EntryKind, Leaf, Observation, refused},
};
use std::{
    collections::{BTreeSet, VecDeque},
    fs::File,
    io,
};

pub(super) struct SymlinkCtx<'a> {
    pub(super) root: &'a File,
    pub(super) git: &'a Git,
    pub(super) base: Option<&'a str>,
}

struct ChainState {
    resolved: Vec<String>,
    pending: VecDeque<String>,
    hops: usize,
    visited_dirs: Vec<String>,
    ended_on_file: bool,
}

pub(super) fn expand_symlink_targets(
    ctx: &SymlinkCtx<'_>,
    paths: &mut Paths,
    extra_dirs: &mut BTreeSet<String>,
) -> io::Result<()> {
    for path in paths.keys().cloned().collect::<Vec<_>>() {
        if Leaf::at(ctx.root, &path)?.stat().is_ok_and(|s| s.kind() == EntryKind::Symlink) {
            walk_symlink_chain(ctx, &path, paths, extra_dirs)?;
        }
    }
    Ok(())
}

fn walk_symlink_chain(
    ctx: &SymlinkCtx<'_>,
    start: &str,
    paths: &mut Paths,
    extra_dirs: &mut BTreeSet<String>,
) -> io::Result<()> {
    let mut state = ChainState {
        pending: start.split('/').map(str::to_owned).collect(),
        resolved: Vec::new(),
        hops: 0,
        visited_dirs: Vec::new(),
        ended_on_file: false,
    };
    while let Some(part) = state.pending.pop_front() {
        let Some(current) = step_relative_path(part, &mut state.resolved)? else { continue };
        visit_symlink_node(ctx, current, &mut state, paths)?;
    }
    finalize_visited_dirs(ctx, &mut state, paths, extra_dirs)
}

fn visit_symlink_node(
    ctx: &SymlinkCtx<'_>,
    current: String,
    state: &mut ChainState,
    paths: &mut Paths,
) -> io::Result<()> {
    let leaf = Leaf::at(ctx.root, &current)?;
    let stat = leaf.stat().map_err(|_| refused("SOURCE_PATH_OUTSIDE_SCOPE"))?;
    match stat.kind() {
        EntryKind::Symlink if stat.links == 1 => follow_symlink(ctx, &leaf, &stat, current, state, paths),
        EntryKind::File if stat.links == 1 && state.pending.is_empty() => {
            include_eligible_leaf(ctx, current, paths)?;
            state.ended_on_file = true;
            Ok(())
        }
        EntryKind::Directory => {
            reject_submodule_dir(ctx, &current)?;
            state.visited_dirs.push(current);
            Ok(())
        }
        _ => Err(refused("SOURCE_PATH_OUTSIDE_SCOPE")),
    }
}

fn follow_symlink(
    ctx: &SymlinkCtx<'_>,
    leaf: &Leaf<'_>,
    stat: &Observation,
    current: String,
    state: &mut ChainState,
    paths: &mut Paths,
) -> io::Result<()> {
    state.hops += 1;
    if state.hops > MAX_LINKS {
        return Err(refused("SOURCE_PATH_OUTSIDE_SCOPE"));
    }
    include_eligible_leaf(ctx, current, paths)?;
    push_relative_target(&leaf.read_link(stat)?, &mut state.resolved, &mut state.pending)
}

fn include_eligible_leaf(ctx: &SymlinkCtx<'_>, path: String, paths: &mut Paths) -> io::Result<()> {
    if let std::collections::btree_map::Entry::Vacant(slot) = paths.entry(path) {
        ensure_leaf_eligible(ctx, slot.key())?;
        slot.insert(false);
    }
    Ok(())
}

fn finalize_visited_dirs(
    ctx: &SymlinkCtx<'_>,
    state: &mut ChainState,
    paths: &Paths,
    extra_dirs: &mut BTreeSet<String>,
) -> io::Result<()> {
    if !state.ended_on_file && !state.resolved.is_empty() {
        let final_dir = state.resolved.join("/");
        if !state.visited_dirs.contains(&final_dir) {
            reject_submodule_dir(ctx, &final_dir)?;
            state.visited_dirs.push(final_dir);
        }
    }
    for dir in &state.visited_dirs {
        if extra_dirs.contains(dir) || has_live_child(ctx.root, paths, dir) {
            continue;
        }
        ensure_dir_eligible(ctx, dir)?;
        extra_dirs.insert(dir.clone());
        for (at, _) in dir.match_indices('/') {
            extra_dirs.insert(dir[..at].to_owned());
        }
    }
    Ok(())
}

fn ensure_leaf_eligible(ctx: &SymlinkCtx<'_>, path: &str) -> io::Result<()> {
    if is_broker_attachment(ctx.root, path)? {
        return Err(refused("SOURCE_PATH_OUTSIDE_SCOPE"));
    }
    if leaf_is_tracked(ctx, path)? || leaf_is_untracked(ctx, path)? {
        Ok(())
    } else {
        Err(refused("SOURCE_PATH_OUTSIDE_SCOPE"))
    }
}

fn leaf_is_tracked(ctx: &SymlinkCtx<'_>, path: &str) -> io::Result<bool> {
    let in_index = ctx.git.has_index_entry(ctx.root, path)?
        && valid_leaf_mode(git_entry_mode(ctx, path, true)?)?;
    let in_head = ctx.base.is_some() && valid_leaf_mode(git_entry_mode(ctx, path, false)?)?;
    Ok(in_index || in_head)
}

fn leaf_is_untracked(ctx: &SymlinkCtx<'_>, path: &str) -> io::Result<bool> {
    let raw = ctx.git.run_literal(
        ctx.root,
        &["ls-files", "--others", "--exclude-standard", "-z", "--", path],
    )?;
    Ok(records_with_dim(&raw, "untracked_files_count")?.any(|entry| entry == path))
}

fn valid_leaf_mode(mode: Option<String>) -> io::Result<bool> {
    match mode.as_deref() {
        Some("100644" | "100755" | "120000") => Ok(true),
        Some("160000") => Err(refused("SOURCE_PATH_OUTSIDE_SCOPE")),
        _ => Ok(false),
    }
}

fn reject_submodule_dir(ctx: &SymlinkCtx<'_>, dir: &str) -> io::Result<()> {
    let embedded = !matches!(
        Leaf::at(ctx.root, &format!("{dir}/.git"))?.stat(),
        Err(ref err) if err.kind() == io::ErrorKind::NotFound
    );
    let head_sub = ctx.base.is_some() && git_entry_mode(ctx, dir, false)?.as_deref() == Some("160000");
    let idx_sub = ctx.git.has_index_entry(ctx.root, dir)?
        && git_entry_mode(ctx, dir, true)?.as_deref() == Some("160000");
    if embedded || head_sub || idx_sub {
        return Err(refused("SOURCE_PATH_OUTSIDE_SCOPE"));
    }
    Ok(())
}

fn ensure_dir_eligible(ctx: &SymlinkCtx<'_>, dir: &str) -> io::Result<()> {
    if ctx.base.is_some() && git_entry_mode(ctx, dir, false)?.as_deref() == Some("040000") {
        return Ok(());
    }
    let others = ctx.git.run_literal(
        ctx.root,
        &["ls-files", "--others", "--exclude-standard", "--directory", "--no-empty-directory", "-z", "--", dir],
    )?;
    if !others.is_empty() || staged_dir_has_eligible_file(ctx, dir)? {
        return Ok(());
    }
    Err(refused("SOURCE_PATH_OUTSIDE_SCOPE"))
}

fn staged_dir_has_eligible_file(ctx: &SymlinkCtx<'_>, dir: &str) -> io::Result<bool> {
    let raw = ctx.git.run_literal(ctx.root, &["ls-files", "--stage", "-z", "--", dir])?;
    let prefix = format!("{dir}/");
    for entry in records_with_dim(&raw, "tracked_files_count")? {
        let (mode, stage, path) = parse_git_record(&entry)?;
        if path == dir && mode == "160000" {
            return Err(refused("SOURCE_PATH_OUTSIDE_SCOPE"));
        }
        if path.starts_with(&prefix)
            && matches!(mode, "100644" | "100755" | "120000")
            && stage == Some("0")
            && !is_broker_attachment(ctx.root, path)?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn git_entry_mode(ctx: &SymlinkCtx<'_>, path: &str, stage: bool) -> io::Result<Option<String>> {
    let raw = if stage {
        ctx.git.run_literal(ctx.root, &["ls-files", "--stage", "-z", "--", path])?
    } else {
        let Some(base) = ctx.base else { return Ok(None) };
        ctx.git.run_literal(ctx.root, &["ls-tree", "-z", base, "--", path])?
    };
    for entry in records_with_dim(&raw, "tracked_files_count")? {
        let (mode, rec_stage, entry_path) = parse_git_record(&entry)?;
        if entry_path != path {
            continue;
        }
        if stage && rec_stage != Some("0") {
            return Err(refused("SOURCE_PATH_OUTSIDE_SCOPE"));
        }
        return Ok(Some(mode.to_owned()));
    }
    Ok(None)
}

fn parse_git_record(entry: &str) -> io::Result<(&str, Option<&str>, &str)> {
    let (meta, path) = entry.split_once('\t').ok_or_else(|| refused("SOURCE_GIT_FAILED"))?;
    let mut parts = meta.split_ascii_whitespace();
    let mode = parts.next().ok_or_else(|| refused("SOURCE_GIT_FAILED"))?;
    Ok((mode, parts.nth(1), path))
}

fn has_live_child(root: &File, paths: &Paths, dir: &str) -> bool {
    let prefix = format!("{dir}/");
    paths
        .range(prefix.clone()..)
        .take_while(|(key, _)| key.starts_with(&prefix))
        .any(|(key, _)| {
            Leaf::at(root, key)
                .and_then(|leaf| leaf.stat())
                .is_ok_and(|stat| matches!(stat.kind(), EntryKind::File | EntryKind::Symlink))
        })
}
