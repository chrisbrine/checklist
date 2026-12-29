//! Bound transcript discovery before proving a Claude conversation.
use super::{ConversationTarget, RECENT, Refusal, TranscriptAccess, valid_tool_use_id};
use checklist_cli_claude_lineage::{
    Scan, directory_id, file_id, is_recent, open_recent_file, scan_directory, transcript_stem,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs::{self, File},
    io,
    os::unix::fs::MetadataExt,
    path::Path,
    sync::{Mutex, PoisonError},
    time::{Duration, SystemTime},
};
use uuid::Uuid;

pub(super) const MAX_FILES: usize = 64;
const MAX_ABSENT_DIRS: usize = 4096;
static ABSENT_SUBAGENTS: Mutex<BTreeMap<(u64, u64), SystemTime>> = Mutex::new(BTreeMap::new());

#[derive(Default)]
pub(super) struct Transcripts {
    pub(super) entries: Vec<Transcript>,
    pub(super) truncated: bool,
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
        let Some(sub) = access.subagents(project, name)? else {
            return Ok(None);
        };
        recent_file_with_mtime(
            access,
            &sub.as_ref().join(&self.name),
            now,
            RECENT,
            Some(self.identity),
        )
    }
}
pub(super) fn newest_transcripts(
    access: &impl TranscriptAccess,
    dir: &Path,
    now: SystemTime,
) -> Result<Transcripts, Refusal> {
    let mut inv = Inventory {
        files: Transcripts::default(),
        now,
        recent_roots: BTreeSet::new(),
        subagent_dirs: Vec::new(),
    };
    let scan = scan_directory(fs::read_dir(dir)?, |e| inv.root_entry(e));
    inv.files.covered(scan);
    for entry in std::mem::take(&mut inv.subagent_dirs) {
        inv.subagents(access, dir, entry)?;
    }
    Ok(inv.files)
}
struct Inventory {
    files: Transcripts,
    now: SystemTime,
    recent_roots: BTreeSet<Uuid>,
    subagent_dirs: Vec<(Uuid, OsString, SystemTime, (u64, u64))>,
}
impl Inventory {
    fn root_entry(&mut self, entry: fs::DirEntry) -> io::Result<()> {
        let (name, meta) = (entry.file_name(), entry.metadata()?);
        let id_pair = (meta.dev(), meta.ino());
        if let Some(id) = directory_id(&meta, &name) {
            self.subagent_dirs
                .push((id, name, meta.modified()?, id_pair));
            return Ok(());
        }
        let Some(id) = file_id(&meta, &name) else {
            return Ok(());
        };
        let changed = meta.modified()?;
        if is_recent(changed, self.now, RECENT) {
            self.recent_roots.insert(id);
            let target = ConversationTarget::root(id);
            self.add(Transcript {
                target,
                name,
                dir: None,
                changed,
                identity: id_pair,
            });
        }
        Ok(())
    }
    fn subagents(
        &mut self,
        access: &impl TranscriptAccess,
        project: &Path,
        (conv, dir, dir_mtime, dir_id): (Uuid, OsString, SystemTime, (u64, u64)),
    ) -> io::Result<()> {
        let absent = ABSENT_SUBAGENTS
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if absent.get(&dir_id) == Some(&dir_mtime) {
            return Ok(());
        }
        drop(absent);
        let Some(subagents) = access.subagents(project, &dir)? else {
            record_absent_subagent_dir(dir_id, dir_mtime);
            return Ok(());
        };
        let path = subagents.as_ref();
        let sub_recent = is_recent(fs::metadata(path)?.modified()?, self.now, RECENT);
        self.files.child_activity |= sub_recent;
        if !sub_recent
            && !is_recent(dir_mtime, self.now, RECENT)
            && !self.recent_roots.contains(&conv)
        {
            return Ok(());
        }
        let scan = scan_directory(fs::read_dir(path)?, |e| self.child_entry(e, conv, &dir));
        self.files.covered(scan);
        Ok(())
    }
    fn child_entry(&mut self, entry: fs::DirEntry, conv: Uuid, dir: &OsString) -> io::Result<()> {
        let name = entry.file_name();
        if !name.as_encoded_bytes().ends_with(b".jsonl") {
            return Ok(());
        }
        let meta = entry.metadata()?;
        let changed = meta.modified()?;
        if !meta.is_file() || !is_recent(changed, self.now, RECENT) {
            return Ok(());
        }
        self.files.child_activity = true;
        if let Some(stem) = transcript_stem(&name).filter(|s| valid_tool_use_id(s)) {
            let target = ConversationTarget {
                conversation: conv,
                subagent: Some(stem.to_owned()),
            };
            let identity = (meta.dev(), meta.ino());
            self.add(Transcript {
                target,
                name,
                dir: Some(dir.clone()),
                changed,
                identity,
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
                .min_by_key(|(_, e)| e.changed)
                .unwrap()
                .0;
            entries.swap_remove(oldest);
        }
    }
}
fn record_absent_subagent_dir(dir_id: (u64, u64), dir_mtime: SystemTime) {
    let mut cache = ABSENT_SUBAGENTS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if cache.len() >= MAX_ABSENT_DIRS && !cache.contains_key(&dir_id) {
        cache.clear();
    }
    cache.insert(dir_id, dir_mtime);
}
pub(super) fn recent_file_with_mtime(
    access: &impl TranscriptAccess,
    path: &Path,
    now: SystemTime,
    window: Duration,
    expected: Option<(u64, u64)>,
) -> Result<Option<(File, SystemTime)>, Refusal> {
    Ok(open_recent_file(
        &|p| access.open(p),
        path,
        now,
        window,
        expected,
    )?)
}
