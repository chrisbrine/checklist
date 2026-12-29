//! CL-878: how many entries of a Claude transcript folder a look reads.
#![cfg(unix)]

use checklist_cli_container_host::{
    Refusal,
    conversation::{ClaudeSearch, Patience},
};
use checklist_cli_container_relay::ConversationTarget;
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};
use uuid::Uuid;

const A: &str = "11111111-2222-4333-8444-555555555555";
const CALL: &str = "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"tool_use\",\"id\":\"toolu_01\",\"name\":\"mcp__checklist__task_get\"}]}}\n";
/// The most entries of one folder that a look may read.
const MAX_DIR_ENTRIES: usize = 32_768;

/// One look for the call, without a wait.
fn look(dir: &Path) -> Result<ConversationTarget, Refusal> {
    let (pinned, refused) = (Duration::MAX, Duration::ZERO);
    ClaudeSearch::default().look((dir, "toolu_01"), None, Patience { pinned, refused })
}

fn project() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("cl-folder-size-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(format!("{A}.jsonl")), CALL).unwrap();
    dir
}

#[test]
fn claude_raw_subagent_scan_limit_prevents_positive_proof() {
    let dir = project();
    let subdir = dir.join(format!("{A}/subagents"));
    fs::create_dir_all(&subdir).unwrap();
    fill(&subdir, MAX_DIR_ENTRIES);
    assert_eq!(look(&dir), Ok(ConversationTarget::root(A.parse().unwrap())));
    fill(&subdir, MAX_DIR_ENTRIES + 1);
    assert_eq!(look(&dir), Err(Refusal::TranscriptLimit));
    fs::remove_dir_all(dir).unwrap();
}

/// The project's own folder has the same limit, and a conversation that an earlier call proved
/// cannot stand in for a folder that nobody read to its end.
#[test]
fn claude_project_folder_scan_limit_prevents_every_proof() {
    let dir = project();
    fill(&dir, MAX_DIR_ENTRIES);
    assert_eq!(look(&dir), Ok(ConversationTarget::root(A.parse().unwrap())));
    fill(&dir, MAX_DIR_ENTRIES + 1);
    assert_eq!(look(&dir), Err(Refusal::TranscriptLimit));
    let (pinned, refused) = (Duration::ZERO, Duration::ZERO);
    let patience = Patience { pinned, refused };
    let earlier = Some(A.parse().unwrap());
    let found = ClaudeSearch::default().look((&dir, "toolu_other"), earlier, patience);
    assert_eq!(found, Err(Refusal::TranscriptLimit));
    fs::remove_dir_all(dir).unwrap();
}

/// Hard links, because so many new files would take the test seconds.
fn fill(dir: &Path, entries: usize) {
    let first = dir.join("0");
    if !first.exists() {
        fs::File::create(&first).unwrap();
    }
    for entry in fs::read_dir(dir).unwrap().count()..entries {
        fs::hard_link(&first, dir.join(entry.to_string())).unwrap();
    }
}

/// CL-878: every conversation of a project was refused when its folder passed 1,024 entries.
#[test]
fn claude_many_old_conversations_do_not_hide_the_live_one() {
    let dir = project();
    let old = SystemTime::now() - Duration::from_secs(20 * 86_400);
    for place in 0..600_u32 {
        let id = format!("{place:08x}-0000-4000-8000-000000000000");
        fs::create_dir(dir.join(&id)).unwrap();
        let path = dir.join(format!("{id}.jsonl"));
        fs::write(&path, CALL).unwrap();
        fs::File::open(&path).unwrap().set_modified(old).unwrap();
    }
    assert!(fs::read_dir(&dir).unwrap().count() > 1_200);
    assert_eq!(look(&dir), Ok(ConversationTarget::root(A.parse().unwrap())));
    let copy = dir.join("ffffffff-0000-4000-8000-000000000000.jsonl");
    fs::write(copy, CALL).unwrap();
    assert_eq!(look(&dir), Err(Refusal::AmbiguousSession));
    fs::remove_dir_all(dir).unwrap();
}
