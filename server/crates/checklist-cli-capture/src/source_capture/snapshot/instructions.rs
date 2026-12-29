use super::super::paths::{refused, relative};
use super::{Entry, MAX_LINKS};
use checklist_domain::{
    source_capture::{MAX_INSTRUCTION_REFS_BYTES, SourceLimitDetails, limit_error},
    source_instructions::is_project_instruction,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    io,
};

pub(super) fn instructions(
    files: &BTreeMap<String, Entry>,
    extra_dirs: &BTreeSet<String>,
) -> io::Result<Vec<Value>> {
    let mut directories: BTreeSet<&str> = files
        .iter()
        .filter(|(_, entry)| !matches!(entry, Entry::Deleted))
        .flat_map(|(path, _)| path.match_indices('/').map(|(at, _)| &path[..at]))
        .collect();
    directories.extend(extra_dirs.iter().map(String::as_str));
    let mut refs = Vec::new();
    for (path, entry) in files {
        match entry {
            Entry::File { sha256, .. } if is_project_instruction(path) => {
                refs.push(json!({"path":path,"sha256":sha256}));
            }
            Entry::Symlink { .. } if is_project_instruction(path) => {
                let (resolved, chain) = resolve(files, &directories, path)?;
                refs.push(linked_instruction(files, path, resolved, chain)?);
            }
            Entry::Symlink { .. } => {
                resolve(files, &directories, path)?;
            }
            _ => {}
        }
    }
    let encoded_len = serde_json::to_vec(&refs).map_err(io::Error::other)?.len();
    if encoded_len > MAX_INSTRUCTION_REFS_BYTES {
        return Err(limit_error(SourceLimitDetails::instruction_refs_bytes(
            encoded_len as u64,
        )));
    }
    Ok(refs)
}

fn linked_instruction(
    files: &BTreeMap<String, Entry>,
    path: &str,
    resolved: String,
    chain: Vec<Value>,
) -> io::Result<Value> {
    let Some(Entry::File { sha256, .. }) = files.get(&resolved) else {
        return Err(refused("SOURCE_UNSUPPORTED_ENTRY"));
    };
    Ok(json!({"path":path,"resolved_path":resolved,"link_chain":chain,"sha256":sha256}))
}

pub(super) fn step_relative_path(part: String, resolved: &mut Vec<String>) -> io::Result<Option<String>> {
    match part.as_str() {
        "." => Ok(None),
        ".." if resolved.pop().is_some() => Ok(None),
        ".." => Err(refused("SOURCE_PATH_OUTSIDE_SCOPE")),
        _ => {
            relative(&part)?;
            resolved.push(part);
            Ok(Some(resolved.join("/")))
        }
    }
}

pub(super) fn push_relative_target(
    target: &str,
    resolved: &mut Vec<String>,
    pending: &mut VecDeque<String>,
) -> io::Result<()> {
    if target.is_empty() || target.starts_with('/') || target.ends_with('/') || target.contains("//") {
        return Err(refused("SOURCE_PATH_OUTSIDE_SCOPE"));
    }
    resolved.pop();
    for segment in target.split('/').rev() {
        pending.push_front(segment.to_owned());
    }
    Ok(())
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
        let Some(current) = step_relative_path(part, &mut resolved)? else {
            continue;
        };
        visit_resolved_entry(files, directories, current, (&mut resolved, &mut pending, &mut chain))?;
    }
    Ok((resolved.join("/"), chain))
}

fn visit_resolved_entry(
    files: &BTreeMap<String, Entry>,
    directories: &BTreeSet<&str>,
    current: String,
    (resolved, pending, chain): (&mut Vec<String>, &mut VecDeque<String>, &mut Vec<Value>),
) -> io::Result<()> {
    match files.get(&current) {
        Some(Entry::Symlink { target, sha256 }) if chain.len() < MAX_LINKS => {
            push_relative_target(target, resolved, pending)?;
            chain.push(json!({"path":current,"target":target,"sha256":sha256}));
            Ok(())
        }
        Some(Entry::File { .. }) if pending.is_empty() => Ok(()),
        _ if directories.contains(current.as_str()) => Ok(()),
        _ => Err(refused("SOURCE_PATH_OUTSIDE_SCOPE")),
    }
}
