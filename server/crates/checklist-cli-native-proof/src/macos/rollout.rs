//! Corroborate a signed Codex host's thread metadata and held vnode. Never
//! treat a user-writable rollout as sufficient evidence on its own.
use serde::Deserialize;
use std::{
    fs::OpenOptions,
    io::{BufRead, BufReader, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};
use uuid::Uuid;

const LIMIT: u64 = 128 * 1024 * 1024;

#[derive(Deserialize)]
struct Kind<'a> {
    #[serde(rename = "type")]
    name: &'a str,
}

#[derive(Deserialize)]
struct Record {
    payload: Scope,
}

#[derive(Deserialize)]
struct Scope {
    id: Option<Uuid>,
    cwd: String,
}

fn accepts(line: &[u8], header: bool, id: Uuid, root: &str) -> Option<bool> {
    let kind = serde_json::from_slice::<Kind<'_>>(line).ok()?.name;
    if !matches!(kind, "session_meta" | "turn_context") {
        return Some(header);
    }
    let scope = serde_json::from_slice::<Record>(line).ok()?.payload;
    let valid = if header {
        kind == "turn_context"
    } else {
        kind == "session_meta" && scope.id == Some(id)
    };
    Some(valid && scope.cwd == root)
}

pub(super) fn matches(path: &Path, id: Uuid, pin: (u32, u64), workspace: &Path) -> bool {
    let Ok(file) = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    else {
        return false;
    };
    let Ok(before) = file.metadata() else {
        return false;
    };
    if !before.is_file() || (before.dev() as u32, before.ino()) != pin || before.len() > LIMIT {
        return false;
    }
    let input = BufReader::new((&file).take(before.len()));
    if check(input, id, workspace) != Some(true) {
        return false;
    }
    file.metadata().is_ok_and(|after| {
        after.len() == before.len()
            && after.mtime() == before.mtime()
            && after.mtime_nsec() == before.mtime_nsec()
            && after.nlink() == 1
    })
}

fn check(mut input: impl BufRead, id: Uuid, root: &Path) -> Option<bool> {
    let expected = root.to_str()?;
    let mut header = false;
    let mut line = Vec::new();
    loop {
        line.clear();
        if input.read_until(b'\n', &mut line).ok()? == 0 {
            return Some(header);
        }
        if !line.ends_with(b"\n") {
            return None;
        }
        if !accepts(&line, header, id, expected)? {
            return Some(false);
        }
        header = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn shared_rollout_metadata_must_stay_within_the_exact_workspace() {
        let id = Uuid::new_v4();
        let root = Path::new("/approved");
        let header = json!({"type":"session_meta","payload":{"id":id,"cwd":root}});
        let other = json!({"type":"event_msg","payload":{"text":"fixture"}});
        let line = format!("{header}\n{other}\n");
        assert_eq!(check(line.as_bytes(), id, root), Some(true));
        assert_ne!(check(line.as_bytes(), id, Path::new("/other")), Some(true));
        assert_ne!(check(line.as_bytes(), Uuid::new_v4(), root), Some(true));
        let foreign = json!({"type":"turn_context","payload":{"cwd":"/other"}});
        let drift = format!("{line}{foreign}\n");
        assert_ne!(check(drift.as_bytes(), id, root), Some(true));
        assert_ne!(check(drift.trim_end().as_bytes(), id, root), Some(true));
    }
}
