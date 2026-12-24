//! Workspace-relative selector parsing for container and canonical host paths.
use checklist_domain::authority::{absolute, overlaps};
use std::io;

pub(super) fn resolve_selector<'a>(
    provider: &str,
    physical: &str,
    frozen: bool,
    path: &'a str,
) -> io::Result<&'a str> {
    if frozen {
        return relative(physical, path);
    }
    if let Ok(selector) = workspace_relative(provider, path) {
        return validate_selector(path == provider, selector);
    }
    if !allows_physical_alias(provider, physical) {
        return Err(io::Error::other("FILE_SCOPE_OUTSIDE_WORKSPACE"));
    }
    relative(physical, path)
}

fn allows_physical_alias(provider: &str, physical: &str) -> bool {
    absolute(provider) && absolute(physical) && !overlaps(provider, physical)
}

pub(super) fn relative<'a>(workspace: &str, path: &'a str) -> io::Result<&'a str> {
    let selector = workspace_relative(workspace, path)?;
    validate_selector(path == workspace, selector)
}

fn validate_selector(is_root: bool, selector: &str) -> io::Result<&str> {
    if is_root
        || selector
            .split('/')
            .all(|part| !matches!(part, "" | "." | ".."))
    {
        Ok(selector)
    } else {
        Err(io::Error::other("FILE_SCOPE_INVALID_PATH"))
    }
}

pub(super) fn workspace_relative<'a>(workspace: &str, path: &'a str) -> io::Result<&'a str> {
    if path == workspace {
        return Ok(".");
    }
    if !path.starts_with('/') {
        return Ok(path);
    }
    let outside = || io::Error::other("FILE_SCOPE_OUTSIDE_WORKSPACE");
    let suffix = path.strip_prefix(workspace).ok_or_else(outside)?;
    if workspace == "/" {
        return Ok(suffix);
    }
    suffix.strip_prefix('/').ok_or_else(outside)
}
