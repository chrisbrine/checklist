//! Windows path normalization, reserved-name filtering, and containment helpers.

use std::{
    io,
    path::{Component, Path, PathBuf},
};

pub(super) const ERROR_DIRECTORY: i32 = 267;
const ERROR_PATH_NOT_FOUND: i32 = 3;

pub fn is_not_dir_error(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(ERROR_DIRECTORY | ERROR_PATH_NOT_FOUND))
}

pub fn split_relative(relative: &str) -> io::Result<Vec<&str>> {
    let outside = || io::Error::new(io::ErrorKind::InvalidData, "SOURCE_PATH_OUTSIDE_SCOPE");
    if relative.is_empty() || relative.contains(['\\', ':', '\0']) {
        return Err(outside());
    }
    let mut parts = Vec::new();
    for part in relative.split('/') {
        if !valid_windows_component(part) {
            return Err(outside());
        }
        parts.push(part);
    }
    Ok(parts)
}

fn valid_windows_component(part: &str) -> bool {
    if part.is_empty()
        || matches!(part, "." | "..")
        || part.ends_with(['.', ' '])
        || part.chars().any(char::is_control)
    {
        return false;
    }
    let stem = part.split('.').next().unwrap_or(part);
    !is_reserved_device_name(stem)
}

fn is_reserved_device_name(stem: &str) -> bool {
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL"
            | "COM1" | "COM2" | "COM3" | "COM4" | "COM5" | "COM6" | "COM7" | "COM8" | "COM9"
            | "LPT1" | "LPT2" | "LPT3" | "LPT4" | "LPT5" | "LPT6" | "LPT7" | "LPT8" | "LPT9"
    )
}

pub(crate) fn extended_path(path: &Path) -> PathBuf {
    let raw = path.as_os_str().to_string_lossy();
    if raw.starts_with(r"\\?\") || raw.starts_with(r"\\.\") {
        return path.to_path_buf();
    }
    if let Some(unc) = raw.strip_prefix(r"\\") {
        return PathBuf::from(format!(r"\\?\UNC\{unc}"));
    }
    if matches!(path.components().next(), Some(Component::Prefix(_))) {
        return PathBuf::from(format!(r"\\?\{raw}"));
    }
    path.to_path_buf()
}

pub fn strip_verbatim(path: &Path) -> PathBuf {
    let raw = path.as_os_str().to_string_lossy();
    if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{unc}"));
    }
    if let Some(rest) = raw.strip_prefix(r"\\?\") {
        return PathBuf::from(rest);
    }
    path.to_path_buf()
}

pub(super) fn same_canonical_path(a: &Path, b: &Path) -> bool {
    let na = strip_verbatim(a).to_string_lossy().to_ascii_lowercase();
    let nb = strip_verbatim(b).to_string_lossy().to_ascii_lowercase();
    na.trim_end_matches('\\') == nb.trim_end_matches('\\')
}

pub(super) fn is_strictly_beneath(child: &Path, root: &Path) -> bool {
    let c = strip_verbatim(child).to_string_lossy().to_ascii_lowercase();
    let r = strip_verbatim(root).to_string_lossy().to_ascii_lowercase();
    let r = r.trim_end_matches('\\');
    c.strip_prefix(r)
        .is_some_and(|rest| rest.starts_with('\\') && rest.len() > 1)
}
