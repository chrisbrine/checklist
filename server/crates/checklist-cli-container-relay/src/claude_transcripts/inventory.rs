//! Bound transcript discovery before proving a Claude conversation.
use super::{ConversationTarget, RECENT, Refusal, TranscriptAccess, valid_tool_use_id};
use checklist_cli_claude_lineage::{
    Scan, directory_id, file_id, is_recent, open_recent_file, scan_directory, transcript_stem,
};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs::{self, File},
    io,
    path::Path,
    sync::{Mutex, PoisonError},
    time::{Duration, SystemTime},
};
use uuid::Uuid;

pub(super) const MAX_FILES: usize = 64;
const MAX_CACHED_DIRS: usize = 4096;
const SUBAGENT_DIR_GRACE: Duration = Duration::from_secs(30 * 60);
type DirId = (u64, u64);
type DirState = (SystemTime, u64);
type SubDir = (Uuid, OsString, DirState, DirId);
type DirCaches = (BTreeMap<DirId, DirState>, BTreeMap<DirId, SystemTime>);
static DIR_CACHES: Mutex<DirCaches> = Mutex::new((BTreeMap::new(), BTreeMap::new()));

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
    pub(super) identity: DirId,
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
        ax: &impl TranscriptAccess,
        project: &Path,
        now: SystemTime,
    ) -> Result<Option<(File, SystemTime)>, Refusal> {
        let sub = self
            .dir
            .as_deref()
            .map(|d| ax.subagents(project, d))
            .transpose()?;
        let path = match sub.as_ref() {
            Some(Some(d)) => d.as_ref().join(&self.name),
            Some(None) => return Ok(None),
            None => project.join(&self.name),
        };
        recent_file_with_mtime(ax, &path, now, RECENT, Some(self.identity))
    }
}
pub(super) fn newest_transcripts(
    ax: &impl TranscriptAccess,
    dir: &Path,
    now: SystemTime,
) -> Result<Transcripts, Refusal> {
    let (files, roots, dirs) = Default::default();
    let mut inv = Inventory {
        files,
        now,
        roots,
        dirs,
    };
    let scan = scan_directory(fs::read_dir(dir)?, |e| inv.root_entry(e));
    inv.files.covered(scan);
    for entry in std::mem::take(&mut inv.dirs) {
        inv.subagents(ax, dir, entry)?;
    }
    Ok(inv.files)
}
struct Inventory {
    files: Transcripts,
    now: SystemTime,
    roots: BTreeSet<Uuid>,
    dirs: Vec<SubDir>,
}
#[cfg(unix)]
fn entry_identity(_entry: &fs::DirEntry, meta: &fs::Metadata) -> io::Result<(DirId, u64)> {
    Ok(((meta.dev(), meta.ino()), meta.nlink()))
}
#[cfg(windows)]
fn entry_identity(entry: &fs::DirEntry, _meta: &fs::Metadata) -> io::Result<(DirId, u64)> {
    checklist_client::transport::win32::fs::path_identity_and_links(&entry.path())
}

impl Inventory {
    fn root_entry(&mut self, entry: fs::DirEntry) -> io::Result<()> {
        let (name, meta) = (entry.file_name(), entry.metadata()?);
        let (identity, nlink) = entry_identity(&entry, &meta)?;
        if let Some(id) = directory_id(&meta, &name) {
            self.dirs
                .push((id, name, (meta.modified()?, nlink), identity));
            return Ok(());
        }
        let Some(id) = file_id(&meta, &name) else {
            return Ok(());
        };
        let changed = meta.modified()?;
        if is_recent(changed, self.now, RECENT) {
            self.roots.insert(id);
            let target = ConversationTarget::root(id);
            self.add(Transcript {
                target,
                name,
                dir: None,
                changed,
                identity,
            });
        }
        Ok(())
    }
    fn subagents(&mut self, ax: &impl TranscriptAccess, dir: &Path, e: SubDir) -> io::Result<()> {
        let (conv, name, state, id) = e;
        if lock_dirs().0.get(&id) == Some(&state) {
            return Ok(());
        }
        let Some(sub) = ax.subagents(dir, &name)? else {
            record_absent(id, state, self.now);
            return Ok(());
        };
        let (path, sub_mtime) = (sub.as_ref(), fs::metadata(sub.as_ref())?.modified()?);
        self.files.child_activity |= is_recent(sub_mtime, self.now, RECENT);
        if !self.should_scan(id, conv, (state.0, sub_mtime)) {
            return Ok(());
        }
        let mut latest = None;
        let scan = scan_directory(fs::read_dir(path)?, |d| {
            self.child_entry(d, (conv, &name), &mut latest)
        });
        update_active_dir(id, latest);
        self.files.covered(scan);
        Ok(())
    }
    fn should_scan(&self, id: DirId, conv: Uuid, (dm, sm): (SystemTime, SystemTime)) -> bool {
        is_recent(sm, self.now, SUBAGENT_DIR_GRACE)
            || is_recent(dm, self.now, SUBAGENT_DIR_GRACE)
            || self.roots.contains(&conv)
            || lock_dirs()
                .1
                .get(&id)
                .is_some_and(|&t| is_recent(t, self.now, RECENT))
    }
    fn child_entry(
        &mut self,
        entry: fs::DirEntry,
        (conv, dir): (Uuid, &OsString),
        latest: &mut Option<SystemTime>,
    ) -> io::Result<()> {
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
        *latest = Some(latest.map_or(changed, |prev| prev.max(changed)));
        if let Some(stem) = transcript_stem(&name).filter(|s| valid_tool_use_id(s)) {
            let target = ConversationTarget {
                conversation: conv,
                subagent: Some(stem.to_owned()),
            };
            let (identity, _) = entry_identity(&entry, &meta)?;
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
            let oldest = (0..entries.len())
                .min_by_key(|&i| entries[i].changed)
                .unwrap();
            entries.swap_remove(oldest);
        }
    }
}
fn lock_dirs() -> std::sync::MutexGuard<'static, DirCaches> {
    DIR_CACHES.lock().unwrap_or_else(PoisonError::into_inner)
}
fn insert_capped<V>(cache: &mut BTreeMap<DirId, V>, id: DirId, val: V) {
    if cache.len() >= MAX_CACHED_DIRS && !cache.contains_key(&id) {
        cache.clear();
    }
    cache.insert(id, val);
}
fn record_absent(id: DirId, state: DirState, now: SystemTime) {
    if !is_recent(state.0, now, RECENT) {
        insert_capped(&mut lock_dirs().0, id, state);
    }
}
fn update_active_dir(id: DirId, latest: Option<SystemTime>) {
    let active = &mut lock_dirs().1;
    if let Some(t) = latest {
        insert_capped(active, id, t);
    } else {
        active.remove(&id);
    }
}
pub(super) fn recent_file_with_mtime(
    ax: &impl TranscriptAccess,
    path: &Path,
    now: SystemTime,
    win: Duration,
    id: Option<DirId>,
) -> Result<Option<(File, SystemTime)>, Refusal> {
    Ok(open_recent_file(&|p| ax.open(p), path, now, win, id)?)
}
