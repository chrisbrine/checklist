use super::super::paths::{refused, relative};
use super::{Entry, MAX_LINKS};
use checklist_domain::source_instructions::is_project_instruction;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    io,
};

pub(super) fn instructions(files: &BTreeMap<String, Entry>) -> io::Result<Vec<Value>> {
    let directories: BTreeSet<_> = files
        .iter()
        .filter(|(_, entry)| !matches!(entry, Entry::Deleted))
        .flat_map(|(path, _)| path.match_indices('/').map(|(at, _)| &path[..at]))
        .collect();
    let mut refs = Vec::new();
    for (path, entry) in files {
        let is_instruction = is_project_instruction(path);
        match entry {
            Entry::File { sha256, .. } if is_instruction => {
                refs.push(json!({"path":path,"sha256":sha256}));
            }
            Entry::Symlink { .. } => {
                let (resolved, chain) = resolve(files, &directories, path)?;
                if is_instruction {
                    refs.push(linked_instruction(files, path, resolved, chain)?);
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
