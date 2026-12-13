use std::{collections::BTreeSet, os::unix::fs::MetadataExt, path::Path};
use uuid::Uuid;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Conversation {
    pub id: Uuid,
    device: u32,
    inode: u64,
}

impl Conversation {
    pub fn worker(id: Uuid) -> Self {
        Self {
            id,
            device: 0,
            inode: 0,
        }
    }

    pub fn held(
        home: &Path,
        pid: u32,
        uid: u32,
        thread: Option<Uuid>,
        root: &Path,
    ) -> Option<Self> {
        let mut found = BTreeSet::new();
        let incomplete = super::files::visit(pid, |path, device, inode| {
            let Some(id) = candidate(home, path, thread) else {
                return false;
            };
            if !verified(path, uid, device, inode) {
                return true;
            }
            if thread.is_some() && !super::rollout::matches(path, id, (device, inode), root) {
                return true;
            }
            found.insert(Conversation { id, device, inode });
            found.len() > 1
        })?;
        if incomplete {
            return None;
        }
        found.pop_first()
    }
}

fn verified(path: &Path, uid: u32, device: u32, inode: u64) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| {
        m.is_file()
            && m.nlink() == 1
            && m.uid() == uid
            && m.mode() & 0o022 == 0
            && (m.dev() as u32, m.ino()) == (device, inode)
            && path.canonicalize().is_ok_and(|p| p == path)
    })
}

fn candidate(home: &Path, path: &Path, thread: Option<Uuid>) -> Option<Uuid> {
    let name = path.file_name()?.to_str()?;
    if let Some(id) = thread {
        let rel = path.strip_prefix(home.join(".codex/sessions")).ok()?;
        return (rel.components().count() == 4
            && name.starts_with("rollout-")
            && name.ends_with(&format!("-{id}.jsonl")))
        .then_some(id);
    }
    let raw = name.strip_suffix(".db")?;
    let id = Uuid::parse_str(raw).ok()?;
    (gemini_registry(home, path.parent()?) && !id.is_nil() && raw == id.to_string()).then_some(id)
}

fn gemini_registry(home: &Path, directory: &Path) -> bool {
    if directory == home.join(".gemini/antigravity-cli/conversations") {
        return true;
    }
    let providers = home.join(".t3/userdata/providers/antigravity");
    let Ok(relative) = directory.strip_prefix(providers) else {
        return false;
    };
    let mut components = relative.iter();
    let Some(profile) = components.next().and_then(|s| s.to_str()) else {
        return false;
    };
    profile.len() == 64
        && profile
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        && components.eq(["antigravity-acp", "conversations"])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn t3_gemini_accepts_only_the_direct_acp_conversation_database() {
        let home = Path::new("/Users/fixture");
        let id = Uuid::new_v4();
        let profile = "a0".repeat(32);
        let db = |key: &str, dir: &str| {
            home.join(format!(
                ".t3/userdata/providers/antigravity/{key}/{dir}/{id}.db"
            ))
        };
        let dir = "antigravity-acp/conversations";
        assert_eq!(candidate(home, &db(&profile, dir), None), Some(id));
        for key in ["other", &"A".repeat(64), &"g".repeat(64), &"a".repeat(63)] {
            assert_eq!(candidate(home, &db(key, dir), None), None);
        }
        for other in [
            "conversations",
            "antigravity-acp/conversations/nested",
            "other/conversations",
        ] {
            assert_eq!(candidate(home, &db(&profile, other), None), None);
        }
        assert_eq!(candidate(home, &db(&profile, dir), Some(id)), None);
    }

    #[test]
    fn only_the_providers_exact_open_conversation_can_match() {
        let home = Path::new("/Users/fixture");
        let id = Uuid::new_v4();
        let rollout = home.join(format!(
            ".codex/sessions/2026/01/02/rollout-date-{id}.jsonl"
        ));
        let db = home.join(format!(".gemini/antigravity-cli/conversations/{id}.db"));
        assert_eq!(candidate(home, &rollout, Some(id)), Some(id));
        assert_eq!(candidate(home, &rollout, Some(Uuid::new_v4())), None);
        assert_eq!(candidate(home, &rollout, None), None);
        assert_eq!(candidate(home, &db, None), Some(id));
        assert_eq!(candidate(home, &db, Some(id)), None);
        assert_eq!(candidate(Path::new("/Users/elsewhere"), &db, None), None);
        assert_eq!(candidate(home, &db.with_extension("db-wal"), None), None);
    }
}
