//! Prove an Antigravity (Gemini) conversation from the provider's held `.db` descriptor.

use crate::Refusal;
use std::path::Path;
use uuid::Uuid;

/// Resolve Antigravity's `conversations/` directory from its command-line flags and `HOME`.
pub(crate) fn conversations_dir(args: &[String], home: &str) -> String {
    let home = home.trim_end_matches('/');
    let gemini_dir = flag_value(args, "--gemini-dir", "--gemini_dir").map_or_else(
        || format!("{home}/.gemini"),
        |value| resolve_under(home, value),
    );
    let app_data = flag_value(args, "--app-data-dir", "--app_data_dir").map_or_else(
        || format!("{}/antigravity-cli", gemini_dir.trim_end_matches('/')),
        |value| resolve_under(&gemini_dir, value),
    );
    format!("{}/conversations/", app_data.trim_end_matches('/'))
}

/// Extract the unique Antigravity conversation UUID from a `<uuid>.db` descriptor path
/// under `conversations_dir`.
pub(crate) fn conversation_from_path(path: &str, conversations_dir: &str) -> Option<Uuid> {
    let relative = path.strip_prefix(conversations_dir)?;
    if relative.contains('/') {
        return None;
    }
    let stem = relative.strip_suffix(".db")?;
    (stem.len() == 36)
        .then(|| Uuid::parse_str(stem).ok())?
        .filter(|id| !id.is_nil())
}

#[cfg(target_os = "linux")]
const MAX_FDS: usize = 4096;

#[cfg(target_os = "linux")]
pub(crate) fn prove(process: &crate::procfs::Process) -> Result<Uuid, Refusal> {
    let home = super::process_home(process)?;
    let args = process.cmdline_args().map_err(|_| Refusal::NoSessionId)?;
    let dir = conversations_dir(&args, &home);
    let root = process.root();
    let fds = process.descriptors().map_err(|_| Refusal::NoSessionId)?;
    let mut found: Option<Uuid> = None;
    for (count, entry) in fds.enumerate() {
        if count >= MAX_FDS {
            return Err(Refusal::NoSessionId);
        }
        let Some(id) = fd_conversation(&root, &dir, entry)? else {
            continue;
        };
        if found.is_some_and(|first| first != id) {
            return Err(Refusal::AmbiguousSession);
        }
        found = Some(id);
    }
    found.ok_or(Refusal::NoSessionId)
}

#[cfg(target_os = "linux")]
fn fd_conversation(
    root: &Path,
    dir: &str,
    entry: std::io::Result<std::fs::DirEntry>,
) -> Result<Option<Uuid>, Refusal> {
    let held = entry.map_err(|_| Refusal::NoSessionId)?.path();
    let target = match std::fs::read_link(&held) {
        Ok(path) => path,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(Refusal::NoSessionId),
    };
    let Some(text) = target.to_str() else {
        return Ok(None);
    };
    let Some(id) = conversation_from_path(text, dir) else {
        return Ok(None);
    };
    matches_contained(root, text, &held)
        .then_some(Some(id))
        .ok_or(Refusal::NoSessionId)
}

#[cfg(target_os = "linux")]
fn matches_contained(root: &Path, path: &str, held: &Path) -> bool {
    use crate::contained;
    use std::{fs, os::unix::fs::MetadataExt};

    let Ok(file) = contained::open_regular(root, path) else {
        return false;
    };
    let (Ok(fresh), Ok(open)) = (file.metadata(), fs::metadata(held)) else {
        return false;
    };
    fresh.is_file()
        && open.is_file()
        && (fresh.dev(), fresh.ino()) == (open.dev(), open.ino())
}

fn flag_value<'a>(args: &'a [String], hyphen: &str, underscore: &str) -> Option<&'a str> {
    let mut iter = args.iter().skip(1);
    let mut value = None;
    while let Some(arg) = iter.next() {
        if arg == "--" {
            break;
        }
        for flag in [hyphen, underscore] {
            if arg == flag {
                value = iter.next().map(String::as_str).filter(|v| !v.is_empty());
            } else if let Some(rest) = arg.strip_prefix(flag).and_then(|s| s.strip_prefix('='))
                && !rest.is_empty()
            {
                value = Some(rest);
            }
        }
    }
    value
}

fn resolve_under(base: &str, value: &str) -> String {
    if Path::new(value).is_absolute() {
        value.to_owned()
    } else {
        format!("{}/{}", base.trim_end_matches('/'), value.trim_start_matches('/'))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_t3_antigravity_and_default_conversations_dirs() {
        let t3_args = [
            "/usr/local/bin/agy",
            "acp",
            "--gemini-dir",
            "/home/agent/.t3/userdata/providers/antigravity/abc",
            "--app-data-dir",
            "antigravity-acp",
        ]
        .map(str::to_owned);
        assert_eq!(
            conversations_dir(&t3_args, "/home/agent"),
            "/home/agent/.t3/userdata/providers/antigravity/abc/antigravity-acp/conversations/"
        );
        let default_args = ["/usr/local/bin/agy", "acp"].map(str::to_owned);
        assert_eq!(
            conversations_dir(&default_args, "/home/agent"),
            "/home/agent/.gemini/antigravity-cli/conversations/"
        );
    }

    #[test]
    fn extracts_only_direct_uuid_db_paths() {
        let dir = "/home/agent/.gemini/antigravity-acp/conversations/";
        let id = Uuid::new_v4();
        assert_eq!(conversation_from_path(&format!("{dir}{id}.db"), dir), Some(id));
        assert_eq!(conversation_from_path(&format!("{dir}{id}.db-wal"), dir), None);
        assert_eq!(conversation_from_path(&format!("{dir}{id}.db (deleted)"), dir), None);
        assert_eq!(conversation_from_path(&format!("{dir}sub/{id}.db"), dir), None);
        assert_eq!(conversation_from_path(&format!("{dir}other.db"), dir), None);
    }
}
