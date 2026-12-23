//! The proof of a Claude call by its transcript line, through the public interface.

use checklist_cli_container_relay::{
    ConversationTarget, Refusal,
    claude_transcripts::{Seen, TranscriptAccess, pinned_fallback, session},
};
use std::{
    ffi::OsStr,
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};
use uuid::Uuid;

struct HookAccess<F>(F);

impl<F: Fn(&Path) -> Option<File>> TranscriptAccess for HookAccess<F> {
    type Directory = PathBuf;

    fn subagents(&self, project: &Path, name: &OsStr) -> io::Result<Option<Self::Directory>> {
        let path = project.join(name).join("subagents");
        Ok(path.is_dir().then_some(path))
    }

    fn open(&self, path: &Path) -> Option<File> {
        (self.0)(path)
    }
}

struct PairFixture {
    dir: PathBuf,
    a: Uuid,
    path_b: PathBuf,
    now: SystemTime,
}

impl PairFixture {
    fn new(prefix: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("{prefix}-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let [a, b] = [Uuid::new_v4(), Uuid::new_v4()];
        let now = SystemTime::now();
        let path_a = dir.join(format!("{a}.jsonl"));
        let path_b = dir.join(format!("{b}.jsonl"));
        write_timed(
            &path_a,
            &call_line("toolu_01", "mcp__checklist__task_list"),
            now,
        );
        write_timed(
            &path_b,
            &call_line("toolu_02", "Bash"),
            now - Duration::from_secs(30),
        );
        Self {
            dir,
            a,
            path_b,
            now,
        }
    }
}

impl Drop for PairFixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn call_line(id: &str, name: &str) -> String {
    format!(
        "{{\"type\":\"assistant\",\"message\":{{\"content\":[{{\"type\":\"tool_use\",\"id\":\"{id}\",\"name\":\"{name}\"}}]}}}}\n"
    )
}

fn first_look(
    access: &impl TranscriptAccess,
    dir: &Path,
    tool_use_id: &str,
    now: SystemTime,
) -> Result<ConversationTarget, Refusal> {
    session(access, dir, tool_use_id, now, &mut Seen::default())
}

fn write_timed(path: &Path, content: &str, modified: SystemTime) {
    fs::write(path, content).unwrap();
    File::open(path).unwrap().set_modified(modified).unwrap();
}

#[test]
fn unread_inventoried_transcript_prevents_positive_proof_and_fallback() {
    let fixture = PairFixture::new("cl-unread");
    let blocked = HookAccess(|path: &Path| {
        (path != fixture.path_b)
            .then(|| File::open(path).ok())
            .flatten()
    });
    assert_eq!(
        first_look(&blocked, &fixture.dir, "toolu_01", fixture.now),
        Err(Refusal::AmbiguousSession)
    );
    assert_eq!(
        pinned_fallback(
            &blocked,
            &fixture.dir,
            "toolu_missing",
            Some(fixture.a),
            fixture.now
        ),
        Err(Refusal::NoSessionId)
    );

    let readable = HookAccess(|path: &Path| File::open(path).ok());
    assert_eq!(
        first_look(&readable, &fixture.dir, "toolu_01", fixture.now),
        Ok(ConversationTarget::root(fixture.a))
    );
    assert_eq!(
        pinned_fallback(
            &readable,
            &fixture.dir,
            "toolu_missing",
            Some(fixture.a),
            fixture.now
        ),
        Ok(ConversationTarget::root(fixture.a))
    );
}

#[test]
fn replacing_an_inventoried_transcript_with_an_older_file_fails_closed() {
    let fixture = PairFixture::new("cl-replace");
    let older = fixture.dir.join("older.tmp");
    let stage = || {
        write_timed(
            &fixture.path_b,
            &call_line("toolu_02", "Bash"),
            fixture.now - Duration::from_secs(30),
        );
        write_timed(
            &older,
            &call_line("toolu_old", "Bash"),
            fixture.now - Duration::from_secs(1200),
        );
    };
    let replacing = HookAccess(|path: &Path| {
        if path == fixture.path_b && older.exists() {
            fs::rename(&older, &fixture.path_b).ok()?;
        }
        File::open(path).ok()
    });
    stage();
    assert_eq!(
        first_look(&replacing, &fixture.dir, "toolu_01", fixture.now),
        Err(Refusal::AmbiguousSession)
    );
    stage();
    assert_eq!(
        pinned_fallback(
            &replacing,
            &fixture.dir,
            "toolu_missing",
            Some(fixture.a),
            fixture.now
        ),
        Err(Refusal::NoSessionId)
    );
}

/// CL-820: a later look finds the call in the new part of a transcript, also when an earlier look
/// saw half of its line. It still sees a second transcript with the same call.
#[test]
fn a_later_look_reads_the_new_lines_and_a_line_that_was_not_complete() {
    let fixture = PairFixture::new("cl-later");
    let access = HookAccess(|path: &Path| File::open(path).ok());
    let path_a = fixture.dir.join(format!("{}.jsonl", fixture.a));
    let mut seen = Seen::default();
    let mut look = || session(&access, &fixture.dir, "toolu_late", fixture.now, &mut seen);
    let line = call_line("toolu_late", "mcp__checklist__task_list");
    let (start, end) = line.split_at(line.len() / 2);
    let append = |path: &Path, text: &str| {
        let mut file = fs::OpenOptions::new().append(true).open(path).unwrap();
        file.write_all(text.as_bytes()).unwrap();
    };
    assert_eq!(look(), Err(Refusal::NoSessionId));
    append(&path_a, start);
    assert_eq!(look(), Err(Refusal::NoSessionId));
    append(&path_a, end);
    assert_eq!(look(), Ok(ConversationTarget::root(fixture.a)));
    fs::write(&path_a, &line).unwrap();
    let anew = look();
    assert_eq!(anew, Ok(ConversationTarget::root(fixture.a)));
}
