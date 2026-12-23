//! Bound transcript discovery before proving a Claude conversation.

use super::{ConversationTarget, RECENT, Refusal, TranscriptAccess, valid_tool_use_id};
use std::{
    ffi::OsString,
    fs::{self, File},
    io,
    os::unix::fs::MetadataExt,
    path::Path,
    time::{Duration, SystemTime},
};
use uuid::Uuid;

const MAX_FILES: usize = 64;
const MAX_DIR_ENTRIES: usize = 1024;

#[derive(Default)]
pub(super) struct Transcripts {
    pub(super) entries: Vec<Transcript>,
    pub(super) truncated: bool,
    pub(super) child_activity: bool,
}

pub(super) struct Transcript {
    pub(super) target: ConversationTarget,
    name: OsString,
    dir: Option<OsString>,
    changed: SystemTime,
    pub(super) identity: (u64, u64),
}

impl Transcript {
    pub(super) fn open(
        &self,
        access: &impl TranscriptAccess,
        project: &Path,
        now: SystemTime,
    ) -> Result<Option<(File, SystemTime)>, Refusal> {
        let Some(name) = &self.dir else {
            return recent_file_with_mtime(
                access,
                &project.join(&self.name),
                now,
                RECENT,
                Some(self.identity),
            );
        };
        let Some(subagents) = access.subagents(project, name)? else {
            return Ok(None);
        };
        let path = subagents.as_ref().join(&self.name);
        recent_file_with_mtime(access, &path, now, RECENT, Some(self.identity))
    }
}

pub(super) fn newest_transcripts(
    access: &impl TranscriptAccess,
    dir: &Path,
    now: SystemTime,
) -> Result<Transcripts, Refusal> {
    let mut inventory = Inventory {
        files: Transcripts::default(),
        now,
    };
    let complete = scan_directory(fs::read_dir(dir)?, |entry| {
        inventory.root_entry(access, dir, entry)
    });
    inventory.files.truncated |= !complete;
    Ok(inventory.files)
}

struct Inventory {
    files: Transcripts,
    now: SystemTime,
}

impl Inventory {
    fn root_entry(
        &mut self,
        access: &impl TranscriptAccess,
        project: &Path,
        entry: fs::DirEntry,
    ) -> io::Result<()> {
        let name = entry.file_name();
        let meta = entry.metadata()?;
        if let Some(id) = directory_id(&meta, &name) {
            return self.subagents(access, project, id, name);
        }
        let Some(id) = file_id(&meta, &name) else {
            return Ok(());
        };
        let changed = meta.modified()?;
        if recent(changed, self.now, RECENT) {
            self.add(Transcript {
                target: ConversationTarget::root(id),
                name,
                dir: None,
                changed,
                identity: (meta.dev(), meta.ino()),
            });
        }
        Ok(())
    }

    fn subagents(
        &mut self,
        access: &impl TranscriptAccess,
        project: &Path,
        conversation: Uuid,
        dir: OsString,
    ) -> io::Result<()> {
        let Some(subagents) = access.subagents(project, &dir)? else {
            return Ok(());
        };
        let path = subagents.as_ref();
        if recent(fs::metadata(path)?.modified()?, self.now, RECENT) {
            self.files.child_activity = true;
        }
        let complete = scan_directory(fs::read_dir(path)?, |entry| {
            self.child_entry(entry, conversation, &dir)
        });
        self.files.truncated |= !complete;
        Ok(())
    }

    fn child_entry(
        &mut self,
        entry: fs::DirEntry,
        conversation: Uuid,
        dir: &OsString,
    ) -> io::Result<()> {
        let name = entry.file_name();
        if !name.as_encoded_bytes().ends_with(b".jsonl") {
            return Ok(());
        }
        let meta = entry.metadata()?;
        if !meta.is_file() {
            return Ok(());
        }
        let changed = meta.modified()?;
        if !recent(changed, self.now, RECENT) {
            return Ok(());
        }
        self.files.child_activity = true;
        if let Some(stem) = transcript_stem(&name).filter(|stem| valid_tool_use_id(stem)) {
            self.add(Transcript {
                target: ConversationTarget {
                    conversation,
                    subagent: Some(stem.to_owned()),
                },
                name,
                dir: Some(dir.clone()),
                changed,
                identity: (meta.dev(), meta.ino()),
            });
        }
        Ok(())
    }

    fn add(&mut self, transcript: Transcript) {
        let entries = &mut self.files.entries;
        entries.push(transcript);
        if entries.len() > MAX_FILES {
            self.files.truncated = true;
            let oldest = entries
                .iter()
                .enumerate()
                .min_by_key(|(_, entry)| entry.changed)
                .map(|(index, _)| index)
                .expect("inventory is over capacity");
            entries.swap_remove(oldest);
        }
    }
}

fn scan_directory(
    mut entries: fs::ReadDir,
    mut visit: impl FnMut(fs::DirEntry) -> io::Result<()>,
) -> bool {
    let mut complete = true;
    for _ in 0..MAX_DIR_ENTRIES {
        let Some(entry) = entries.next() else {
            return complete;
        };
        complete &= entry.and_then(&mut visit).is_ok();
    }
    false
}

fn directory_id(metadata: &fs::Metadata, name: &OsString) -> Option<Uuid> {
    metadata
        .is_dir()
        .then(|| name.to_str().and_then(parse_uuid))?
}

fn file_id(metadata: &fs::Metadata, name: &OsString) -> Option<Uuid> {
    metadata
        .is_file()
        .then(|| transcript_stem(name).and_then(parse_uuid))?
}

fn transcript_stem(name: &OsString) -> Option<&str> {
    name.to_str()?.strip_suffix(".jsonl")
}

fn parse_uuid(stem: &str) -> Option<Uuid> {
    (stem.len() == 36)
        .then(|| Uuid::parse_str(stem).ok())?
        .filter(|id| !id.is_nil())
}

fn recent(changed: SystemTime, now: SystemTime, window: Duration) -> bool {
    now.duration_since(changed)
        .map_or(true, |age| age <= window)
}

pub(super) fn recent_file_with_mtime(
    access: &impl TranscriptAccess,
    path: &Path,
    now: SystemTime,
    window: Duration,
    expected: Option<(u64, u64)>,
) -> Result<Option<(File, SystemTime)>, Refusal> {
    let Some(file) = access.open(path) else {
        return Ok(None);
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Ok(None);
    }
    if expected.is_some_and(|id| (metadata.dev(), metadata.ino()) != id) {
        return Ok(None);
    }
    let changed = metadata.modified()?;
    Ok(recent(changed, now, window).then_some((file, changed)))
}
