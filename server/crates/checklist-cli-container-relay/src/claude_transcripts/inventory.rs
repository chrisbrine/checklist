//! Bound transcript discovery before proving a Claude conversation.

use super::{ConversationTarget, RECENT, Refusal, TranscriptAccess, valid_tool_use_id};
use checklist_cli_claude_lineage::{
    Scan, directory_id, file_id, is_recent, open_recent_file, scan_directory, transcript_stem,
};
use std::{
    ffi::OsString,
    fs::{self, File},
    io,
    os::unix::fs::MetadataExt,
    path::Path,
    time::{Duration, SystemTime},
};
use uuid::Uuid;

pub(super) const MAX_FILES: usize = 64;

#[derive(Default)]
pub(super) struct Transcripts {
    pub(super) entries: Vec<Transcript>,
    pub(super) truncated: bool,
    /// A folder has more entries than one look may read.
    pub(super) over_limit: bool,
    pub(super) child_activity: bool,
}

pub(super) struct Transcript {
    pub(super) target: ConversationTarget,
    name: OsString,
    dir: Option<OsString>,
    changed: SystemTime,
    pub(super) identity: (u64, u64),
}

impl Transcripts {
    fn covered(&mut self, scan: Scan) {
        self.truncated |= scan != Scan::Complete;
        self.over_limit |= scan == Scan::OverLimit;
    }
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
    let scan = scan_directory(fs::read_dir(dir)?, |entry| {
        inventory.root_entry(access, dir, entry)
    });
    inventory.files.covered(scan);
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
        if is_recent(changed, self.now, RECENT) {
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
        if is_recent(fs::metadata(path)?.modified()?, self.now, RECENT) {
            self.files.child_activity = true;
        }
        let scan = scan_directory(fs::read_dir(path)?, |entry| {
            self.child_entry(entry, conversation, &dir)
        });
        self.files.covered(scan);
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
        if !is_recent(changed, self.now, RECENT) {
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

pub(super) fn recent_file_with_mtime(
    access: &impl TranscriptAccess,
    path: &Path,
    now: SystemTime,
    window: Duration,
    expected: Option<(u64, u64)>,
) -> Result<Option<(File, SystemTime)>, Refusal> {
    let open = |p: &Path| access.open(p);
    Ok(open_recent_file(&open, path, now, window, expected)?)
}
