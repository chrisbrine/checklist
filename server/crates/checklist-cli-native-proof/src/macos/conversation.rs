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
    let dir = home.join(".gemini/antigravity-cli/conversations");
    let raw = name.strip_suffix(".db")?;
    let id = Uuid::parse_str(raw).ok()?;
    (path.parent()? == dir && !id.is_nil() && raw == id.to_string()).then_some(id)
}

#[cfg(test)]
mod tests {
    use super::*;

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
